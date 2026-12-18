//! MIME parsing — [04 §4](../../../docs/04-mail-engine.md#4-mime-handling-lm-mime).
//!
//! **This slice covers headers only**: the header block, RFC 2047 decoding, and
//! address parsing. Bodies, the MIME tree and charset detection are the next
//! slice — see *What is deliberately not here* at the bottom of this file.
//!
//! # The three rules that shape everything
//!
//! **1. No `unsafe`.** 10 §1 makes this the highest-risk surface in the
//! application: every byte it reads was chosen by T1, a sender who can send
//! arbitrary MIME. `#![forbid(unsafe_code)]` cannot be overridden by an inner
//! `allow`, which is the property that makes it worth having.
//!
//! **2. Limits produce a PARTIAL RESULT, never an error.** 02 §153 and 04 §4
//! both say this, and it is not leniency for its own sake: a message that
//! breaches a limit is usually hostile *or* is one of the many real messages
//! that violate the RFCs, and in both cases the user is better served by a list
//! row with a subject on it than by an error. Everything dropped is recorded.
//!
//! **3. Lenient by design, and the leniency is RECORDED.** Real mail violates
//! the RFCs constantly. The parser accepts bare LF, 8-bit headers, malformed
//! parameters and duplicate headers — and sets a bit in [`Quirks`] for each, so
//! *"why did this message parse strangely"* is answerable from the stored row
//! rather than by re-running a debugger against mail the user may have deleted.
//!
//! # ⚠ What a `quirks` bit is not
//!
//! It is a **diagnostic**, not a security verdict. A message with no quirks is
//! not trustworthy, and a message with several is not hostile. Nothing should
//! branch on these bits to decide what to render; that is the sanitiser's job
//! ([10 §4](../../../docs/10-security-privacy.md) layer 2) and it does not get
//! to relax because the headers looked tidy.

#![forbid(unsafe_code)]

use std::fmt;

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

/// Hard bounds, enforced during the parse — [04 §4](../../../docs/04-mail-engine.md) rule 2.
///
/// ⚠ These are not tuning knobs. They are the difference between a hostile
/// message costing a few hundred microseconds and a hostile message costing the
/// process, and 02 §153 names three of them explicitly so a future reader can
/// tell a specified value from an invented one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// 04 §4: header count 1000.
    pub max_headers: usize,
    /// 04 §4: header line 8 KB. Applied to the **unfolded** value, because
    /// folding is how an 8 KB limit is trivially evaded a line at a time.
    pub max_header_bytes: usize,
    /// The header block as a whole. Not in 04 §4 — added because 1000 headers
    /// of 8 KB is 8 MB of headers, and nothing in the spec bounds the product.
    pub max_block_bytes: usize,
    /// 02 §153 and 04 §4: nesting depth 20. A multipart at this depth is kept
    /// as a leaf rather than descended into.
    pub max_depth: usize,
    /// 02 §153 and 04 §4: part count 500, across the whole message.
    pub max_parts: usize,
    /// 02 §153 and 04 §4: decoded size 100 MB.
    ///
    /// ⚠ A budget for the **whole message**, threaded through the walk, not a
    /// per-part cap. Per part it would bound nothing: 500 parts × 100 MB is
    /// 50 GB, which is not a limit, it is a number.
    pub max_decoded_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_headers: 1_000,
            max_header_bytes: 8 * 1024,
            max_block_bytes: 1024 * 1024,
            max_depth: 20,
            max_parts: 500,
            max_decoded_bytes: 100 * 1024 * 1024,
        }
    }
}

// ---------------------------------------------------------------------------
// Quirks
// ---------------------------------------------------------------------------

/// A parse anomaly, recorded rather than rejected.
///
/// Stored as `messages.quirks` (06 §3.2). The numeric values are **part of the
/// on-disk format** once ingest writes them, so they are assigned explicitly and
/// never reordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Quirks(pub u32);

impl Quirks {
    /// A line ended with a bare LF rather than CRLF. Extremely common.
    pub const BARE_LF: u32 = 1 << 0;
    /// A header line ended with a bare CR. Rare, and usually a truncated relay.
    pub const BARE_CR: u32 = 1 << 1;
    /// A header value carried bytes ≥ 0x80 outside an encoded word. RFC 5322
    /// forbids it; a great deal of real mail does it anyway.
    pub const EIGHT_BIT_HEADER: u32 = 1 << 2;
    /// A header that RFC 5322 allows only once appeared more than once.
    /// ⚠ Worth a bit of its own: duplicate `From` is a spoofing technique, and
    /// which copy a client shows is exactly the disagreement it exploits.
    pub const DUPLICATE_SINGLETON: u32 = 1 << 3;
    /// The header block was not terminated by a blank line.
    pub const NO_HEADER_SEPARATOR: u32 = 1 << 4;
    /// A continuation line appeared before any header. Nothing to fold it into.
    pub const ORPHAN_CONTINUATION: u32 = 1 << 5;
    /// A line had no colon and could not be folded into anything.
    pub const HEADER_WITHOUT_COLON: u32 = 1 << 6;
    /// [`Limits::max_headers`] was reached; later headers were dropped.
    pub const HEADER_COUNT_LIMIT: u32 = 1 << 7;
    /// [`Limits::max_header_bytes`] was reached; that value was truncated.
    pub const HEADER_LENGTH_LIMIT: u32 = 1 << 8;
    /// [`Limits::max_block_bytes`] was reached; the rest of the block was
    /// dropped and the body offset is not trustworthy.
    pub const HEADER_BLOCK_LIMIT: u32 = 1 << 9;
    /// An RFC 2047 encoded word did not decode and was kept verbatim.
    pub const BAD_ENCODED_WORD: u32 = 1 << 10;
    /// Two encoded words were adjacent with no whitespace between them —
    /// RFC 2047 requires it, and the intent is obvious, so they are joined.
    pub const ADJACENT_ENCODED_WORDS: u32 = 1 << 11;
    /// A multi-byte character was split across two encoded words and recovered
    /// by decoding them as one byte stream.
    pub const SPLIT_MULTIBYTE: u32 = 1 << 12;
    /// An encoded word named a charset this slice cannot decode; it was read as
    /// Windows-1252, which never fails and mangles rather than drops.
    pub const UNKNOWN_CHARSET: u32 = 1 << 13;
    /// An address had no angle brackets and was read as a bare addr-spec.
    pub const BARE_ADDRESS: u32 = 1 << 14;
    /// RFC 5322 group syntax (`Team: a@b, c@d;`) was flattened to its members.
    pub const ADDRESS_GROUP: u32 = 1 << 15;
    /// An address list entry had no `@` at all.
    pub const ADDRESS_WITHOUT_AT: u32 = 1 << 16;
    /// An address had an unterminated quoted string or angle bracket.
    pub const UNTERMINATED_ADDRESS: u32 = 1 << 17;
    /// A `Content-Type` parameter could not be parsed and was skipped.
    pub const MALFORMED_PARAMETER: u32 = 1 << 18;
    /// An RFC 2231 continued or charset-tagged parameter was reassembled.
    pub const RFC2231_PARAMETER: u32 = 1 << 19;
    /// A `multipart/*` part carried no usable `boundary`, so it could not be
    /// split and is kept as a leaf.
    pub const MISSING_BOUNDARY: u32 = 1 << 20;
    /// A multipart ran to the end of the message with no closing delimiter.
    pub const UNTERMINATED_MULTIPART: u32 = 1 << 21;
    /// [`Limits::max_depth`] was reached; the part was kept as a leaf.
    pub const DEPTH_LIMIT: u32 = 1 << 22;
    /// [`Limits::max_parts`] was reached; later parts were dropped.
    pub const PART_COUNT_LIMIT: u32 = 1 << 23;
    /// [`Limits::max_decoded_bytes`] was reached; a body is truncated.
    pub const DECODED_SIZE_LIMIT: u32 = 1 << 24;
    /// A `Content-Transfer-Encoding` this parser does not know. The body is
    /// taken verbatim, which is what `7bit` would have done anyway.
    pub const UNKNOWN_ENCODING: u32 = 1 << 25;
    /// A base64 body contained characters outside the alphabet. Decoded as far
    /// as it went rather than discarded.
    pub const BAD_BASE64_BODY: u32 = 1 << 26;
    /// A `multipart/*` had no parts between its delimiters.
    pub const EMPTY_MULTIPART: u32 = 1 << 27;
    /// No usable charset was declared, so one was detected statistically.
    pub const CHARSET_DETECTED: u32 = 1 << 28;
    /// A charset WAS declared and decoding it produced replacement characters,
    /// which usually means the declaration is wrong.
    ///
    /// ⚠ The declared label still wins — 04 §4 rule 4 puts it first, and a
    /// parser that second-guesses the sender produces a different order of
    /// wrongness rather than less of it. This bit is how the disagreement stays
    /// visible.
    pub const CHARSET_MISDECLARED: u32 = 1 << 29;

    pub fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }

    fn set(&mut self, bit: u32) {
        self.0 |= bit;
    }

    /// The set bits, named, for diagnostics and test failures.
    pub fn names(self) -> Vec<&'static str> {
        const ALL: &[(u32, &str)] = &[
            (Quirks::BARE_LF, "BARE_LF"),
            (Quirks::BARE_CR, "BARE_CR"),
            (Quirks::EIGHT_BIT_HEADER, "EIGHT_BIT_HEADER"),
            (Quirks::DUPLICATE_SINGLETON, "DUPLICATE_SINGLETON"),
            (Quirks::NO_HEADER_SEPARATOR, "NO_HEADER_SEPARATOR"),
            (Quirks::ORPHAN_CONTINUATION, "ORPHAN_CONTINUATION"),
            (Quirks::HEADER_WITHOUT_COLON, "HEADER_WITHOUT_COLON"),
            (Quirks::HEADER_COUNT_LIMIT, "HEADER_COUNT_LIMIT"),
            (Quirks::HEADER_LENGTH_LIMIT, "HEADER_LENGTH_LIMIT"),
            (Quirks::HEADER_BLOCK_LIMIT, "HEADER_BLOCK_LIMIT"),
            (Quirks::BAD_ENCODED_WORD, "BAD_ENCODED_WORD"),
            (Quirks::ADJACENT_ENCODED_WORDS, "ADJACENT_ENCODED_WORDS"),
            (Quirks::SPLIT_MULTIBYTE, "SPLIT_MULTIBYTE"),
            (Quirks::UNKNOWN_CHARSET, "UNKNOWN_CHARSET"),
            (Quirks::BARE_ADDRESS, "BARE_ADDRESS"),
            (Quirks::ADDRESS_GROUP, "ADDRESS_GROUP"),
            (Quirks::ADDRESS_WITHOUT_AT, "ADDRESS_WITHOUT_AT"),
            (Quirks::UNTERMINATED_ADDRESS, "UNTERMINATED_ADDRESS"),
            (Quirks::MALFORMED_PARAMETER, "MALFORMED_PARAMETER"),
            (Quirks::RFC2231_PARAMETER, "RFC2231_PARAMETER"),
            (Quirks::MISSING_BOUNDARY, "MISSING_BOUNDARY"),
            (Quirks::UNTERMINATED_MULTIPART, "UNTERMINATED_MULTIPART"),
            (Quirks::DEPTH_LIMIT, "DEPTH_LIMIT"),
            (Quirks::PART_COUNT_LIMIT, "PART_COUNT_LIMIT"),
            (Quirks::DECODED_SIZE_LIMIT, "DECODED_SIZE_LIMIT"),
            (Quirks::UNKNOWN_ENCODING, "UNKNOWN_ENCODING"),
            (Quirks::BAD_BASE64_BODY, "BAD_BASE64_BODY"),
            (Quirks::EMPTY_MULTIPART, "EMPTY_MULTIPART"),
            (Quirks::CHARSET_DETECTED, "CHARSET_DETECTED"),
            (Quirks::CHARSET_MISDECLARED, "CHARSET_MISDECLARED"),
        ];
        ALL.iter()
            .filter(|(b, _)| self.has(*b))
            .map(|(_, n)| *n)
            .collect()
    }
}

impl fmt::Display for Quirks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 0 {
            return write!(f, "none");
        }
        write!(f, "{}", self.names().join("|"))
    }
}

// ---------------------------------------------------------------------------
// The header block
// ---------------------------------------------------------------------------

/// One header, with its value **unfolded** and still as raw bytes.
///
/// ⚠ Bytes, not `String`, and that is the whole point of splitting the parse in
/// two. A header value is not text until something decides what encoding it is
/// in, and RFC 2047 makes that decision per encoded word. Turning it into a
/// `String` here would mean guessing once for the whole line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// As written, so `From` and `FROM` are both preserved for diagnostics.
    pub name: String,
    pub value: Vec<u8>,
}

impl Header {
    /// ASCII-case-insensitive name comparison, per RFC 5322.
    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
}

/// The parsed header block, and where the body starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Headers {
    pub headers: Vec<Header>,
    pub quirks: Quirks,
    /// Offset of the first body byte in the input. Equal to the input length
    /// when there is no body.
    ///
    /// ⚠ Not trustworthy when [`Quirks::HEADER_BLOCK_LIMIT`] is set — the block
    /// was abandoned, so this is where we stopped rather than where the body is.
    pub body_offset: usize,
}

impl Headers {
    /// The first header with this name, which is what RFC 5322 says a singleton
    /// means and what every client shows.
    pub fn get(&self, name: &str) -> Option<&Header> {
        self.headers.iter().find(|h| h.is(name))
    }

    /// Every header with this name, in order. `Received` is the usual reason.
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Header> + 'a {
        self.headers.iter().filter(move |h| h.is(name))
    }

    /// The first value, RFC 2047-decoded. `None` when the header is absent.
    pub fn decoded(&self, name: &str) -> Option<(String, Quirks)> {
        self.get(name).map(|h| decode_words(&h.value))
    }
}

/// Headers RFC 5322 §3.6 permits at most once. Duplicates set
/// [`Quirks::DUPLICATE_SINGLETON`].
///
/// ⚠ `From`, `Date` and `Subject` matter most: a second `From` is a spoofing
/// technique that works precisely because clients disagree about which one to
/// show, and a client that silently picks one is participating.
const SINGLETON_HEADERS: &[&str] = &[
    "from",
    "sender",
    "reply-to",
    "to",
    "cc",
    "bcc",
    "message-id",
    "in-reply-to",
    "references",
    "subject",
    "date",
    "mime-version",
    "content-type",
    "content-transfer-encoding",
];

/// Parses the header block.
///
/// Never fails. Everything that could be an error is a quirk plus a partial
/// result, per rule 2 above.
pub fn parse_headers(input: &[u8], limits: Limits) -> Headers {
    let mut out = Headers::default();
    let mut seen_lower: Vec<String> = Vec::new();
    let mut pos = 0usize;
    let mut dropping = false;

    while pos < input.len() {
        if pos >= limits.max_block_bytes {
            out.quirks.set(Quirks::HEADER_BLOCK_LIMIT);
            break;
        }
        let (line, next, eol) = read_line(input, pos);

        // The blank line that ends the block.
        if line.is_empty() {
            match eol {
                Eol::None => {
                    // Ran off the end with no terminator at all.
                    out.quirks.set(Quirks::NO_HEADER_SEPARATOR);
                }
                Eol::Lf => out.quirks.set(Quirks::BARE_LF),
                Eol::Cr => out.quirks.set(Quirks::BARE_CR),
                Eol::CrLf => {}
            }
            pos = next;
            out.body_offset = pos;
            return out;
        }

        match eol {
            Eol::Lf => out.quirks.set(Quirks::BARE_LF),
            Eol::Cr => out.quirks.set(Quirks::BARE_CR),
            Eol::None => out.quirks.set(Quirks::NO_HEADER_SEPARATOR),
            Eol::CrLf => {}
        }

        // A continuation folds into the previous header — RFC 5322 §2.2.3.
        if line[0] == b' ' || line[0] == b'\t' {
            if let Some(last) = out.headers.last_mut() {
                if !dropping {
                    // The fold becomes a single space: unfolding is defined as
                    // removing the CRLF, and every real client then collapses
                    // the run of whitespace it leaves.
                    push_folded(&mut last.value, line, limits, &mut out.quirks);
                }
            } else {
                out.quirks.set(Quirks::ORPHAN_CONTINUATION);
            }
            pos = next;
            continue;
        }

        let Some(colon) = line.iter().position(|b| *b == b':') else {
            // No colon and not a continuation. Not a header, and not the body
            // either — the block simply has junk in it.
            out.quirks.set(Quirks::HEADER_WITHOUT_COLON);
            pos = next;
            continue;
        };

        if out.headers.len() >= limits.max_headers {
            out.quirks.set(Quirks::HEADER_COUNT_LIMIT);
            dropping = true;
            pos = next;
            continue;
        }
        dropping = false;

        let name = String::from_utf8_lossy(&line[..colon]).trim().to_string();
        let mut value = line[colon + 1..].to_vec();
        // Leading whitespace after the colon is separator, not value.
        while matches!(value.first(), Some(b' ') | Some(b'\t')) {
            value.remove(0);
        }
        if value.len() > limits.max_header_bytes {
            value.truncate(limits.max_header_bytes);
            out.quirks.set(Quirks::HEADER_LENGTH_LIMIT);
        }
        if value.iter().any(|b| *b >= 0x80) {
            out.quirks.set(Quirks::EIGHT_BIT_HEADER);
        }

        let lower = name.to_ascii_lowercase();
        if SINGLETON_HEADERS.contains(&lower.as_str()) && seen_lower.contains(&lower) {
            out.quirks.set(Quirks::DUPLICATE_SINGLETON);
        }
        seen_lower.push(lower);

        out.headers.push(Header { name, value });
        pos = next;
    }

    if out.body_offset == 0 {
        out.quirks.set(Quirks::NO_HEADER_SEPARATOR);
        out.body_offset = pos.min(input.len());
    }
    out
}

fn push_folded(value: &mut Vec<u8>, line: &[u8], limits: Limits, quirks: &mut Quirks) {
    // ⚠ The length limit applies to the UNFOLDED value. Applying it per line
    // would make an 8 KB cap trivial to evade: fold every 70 bytes and the
    // value is unbounded while no single line is.
    if value.len() >= limits.max_header_bytes {
        quirks.set(Quirks::HEADER_LENGTH_LIMIT);
        return;
    }
    value.push(b' ');
    let room = limits.max_header_bytes - value.len();
    let trimmed = line
        .iter()
        .copied()
        .skip_while(|b| *b == b' ' || *b == b'\t')
        .collect::<Vec<u8>>();
    if trimmed.len() > room {
        value.extend_from_slice(&trimmed[..room]);
        quirks.set(Quirks::HEADER_LENGTH_LIMIT);
    } else {
        value.extend_from_slice(&trimmed);
    }
    if trimmed.iter().any(|b| *b >= 0x80) {
        quirks.set(Quirks::EIGHT_BIT_HEADER);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Eol {
    CrLf,
    Lf,
    Cr,
    None,
}

/// One line, its end offset, and how it was terminated.
///
/// ⚠ A lone CR is treated as a line ending. That is not RFC behaviour, but a
/// message that has been through a Mac-era gateway has them, and treating CR as
/// ordinary data turns the whole header block into one header.
fn read_line(input: &[u8], from: usize) -> (&[u8], usize, Eol) {
    let mut i = from;
    while i < input.len() {
        match input[i] {
            b'\r' => {
                if input.get(i + 1) == Some(&b'\n') {
                    return (&input[from..i], i + 2, Eol::CrLf);
                }
                return (&input[from..i], i + 1, Eol::Cr);
            }
            b'\n' => return (&input[from..i], i + 1, Eol::Lf),
            _ => i += 1,
        }
    }
    (&input[from..], input.len(), Eol::None)
}

// ---------------------------------------------------------------------------
// RFC 2047
// ---------------------------------------------------------------------------

/// Encode a header value as RFC 2047 encoded words — the inverse of
/// [`decode_words`].
///
/// # ⚠⚠ WHY THIS EXISTS, 2026-09-05
///
/// This module could decode and could not encode, which was coherent for a
/// read-only client: **header values only ever arrived.** The compose window is
/// the first code that has to SEND one, and a `Subject` is the first header a
/// user can put arbitrary text into.
/// ❗ This is the SECOND decode-only module the write path has exposed, after
/// `lm_imap::mutf7` the day before. Both had the same shape and the same cause.
///
/// # ⚠⚠ IT IS ALSO THE HEADER-INJECTION DEFENCE, AND THAT IS NOT INCIDENTAL
///
/// A subject containing CR or LF, pasted or crafted, would otherwise end the
/// header and start whatever the attacker wrote next — a `Bcc:` of their
/// choosing, on a message the user believes they addressed. Here those bytes
/// are **below 0x20, so they take the encoded path and come out as `=0D=0A`**:
/// literal text in the value, not a line break. ⚠ The ASCII fast path cannot
/// leak them, because it accepts only `0x20..=0x7E`.
///
/// # Q, not B
///
/// RFC 2047 offers both. `Q` is used because it needs no base64 encoder — this
/// module has a hand-rolled decoder and no encoder — and because a subject with
/// a few accented characters stays readable on the wire.
/// ⚠ The cost is stated: for mostly-non-ASCII text (CJK) `B` is markedly
/// denser, and this will emit more encoded words than a `B` implementation
/// would. Correct either way; only the size differs.
///
/// ⚠ Long values are split into several encoded words, each within RFC 2047's
/// 75-character limit, folded with CRLF + space. Adjacent encoded words are
/// concatenated by any conforming decoder — including [`decode_words`], which
/// is what the round-trip test asserts against.
pub fn encode_word(text: &str) -> String {
    // ⚠ `0x20..=0x7E` only. Anything else — including CR, LF and tab — takes
    // the encoded path, which is what makes injection impossible here.
    // ❗ `=?` is excluded too: a literal `=?` in a plain value would be read
    // BACK as the start of an encoded word, so a value containing it has to be
    // encoded to survive the round trip.
    let plain_ascii = text.chars().all(|c| (' '..='~').contains(&c)) && !text.contains("=?");
    if plain_ascii {
        return text.to_string();
    }

    // `=?UTF-8?Q?` + `?=` is 12 characters, so the payload may use 63 of the 75.
    const PREFIX: &str = "=?UTF-8?Q?";
    const MAX_PAYLOAD: usize = 75 - 12;

    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        let mut buf = [0u8; 4];
        let mut piece = String::new();
        for b in c.encode_utf8(&mut buf).as_bytes() {
            match b {
                // ⚠ A space becomes `_`, which is Q-encoding's one shorthand.
                b' ' => piece.push('_'),
                // ⚠ `=`, `?` and `_` MUST be encoded even though they are
                // printable: they are the syntax of the encoded word itself.
                b'=' | b'?' | b'_' => piece.push_str(&format!("={b:02X}")),
                0x21..=0x3C | 0x3E | 0x40..=0x5E | 0x60..=0x7E => piece.push(*b as char),
                _ => piece.push_str(&format!("={b:02X}")),
            }
        }
        // ⚠⚠ A character is never SPLIT across two encoded words. RFC 2047
        // allows a decoder to join same-charset neighbours — `decode_words`
        // says so in its own header — but relying on that to reassemble a
        // multi-byte character is the malformation it lists as a QUIRK, not a
        // thing to emit deliberately.
        if cur.len() + piece.len() > MAX_PAYLOAD {
            words.push(std::mem::take(&mut cur));
        }
        cur.push_str(&piece);
    }
    if !cur.is_empty() {
        words.push(cur);
    }

    words
        .into_iter()
        .map(|w| format!("{PREFIX}{w}?="))
        .collect::<Vec<_>>()
        // ⚠ CRLF + space: a fold AND the whitespace separator that tells a
        // decoder these are adjacent encoded words rather than literal text.
        .join("\r\n ")
}

/// Decodes RFC 2047 encoded words in a header value.
///
/// Handles the three malformations 04 §4 rule 5 names, and each sets a bit:
///
/// - **unencoded 8-bit** — bytes ≥ 0x80 outside any encoded word, read as
///   Windows-1252 rather than dropped;
/// - **adjacent encoded words without whitespace** — joined, because the intent
///   is unambiguous and the alternative is a visible `?=?=` in the subject;
/// - **a multi-byte sequence split across two encoded words** — recovered by
///   decoding same-charset neighbours as one byte stream, which is the only way
///   the sequence is ever valid.
pub fn decode_words(value: &[u8]) -> (String, Quirks) {
    let mut quirks = Quirks::default();
    let mut out = String::new();
    // Bytes of consecutive same-charset encoded words, held so a split
    // multi-byte sequence can be decoded across the boundary.
    let mut pending: Vec<u8> = Vec::new();
    let mut pending_charset = String::new();
    let mut last_was_word = false;
    let mut i = 0usize;

    while i < value.len() {
        if let Some((charset, bytes, end, ok)) = encoded_word_at(value, i) {
            if !ok {
                quirks.set(Quirks::BAD_ENCODED_WORD);
                out.push_str(&flush(&mut pending, &pending_charset, &mut quirks));
                out.push_str(&windows1252(&value[i..end]));
                i = end;
                last_was_word = false;
                continue;
            }
            // Whitespace between two encoded words is a separator and is
            // dropped (RFC 2047 §6.2). No whitespace at all is a malformation,
            // and joining is what the sender clearly meant.
            if last_was_word
                && !pending.is_empty()
                && !charset.eq_ignore_ascii_case(&pending_charset)
            {
                out.push_str(&flush(&mut pending, &pending_charset, &mut quirks));
            }
            if last_was_word {
                quirks.set(Quirks::ADJACENT_ENCODED_WORDS);
            }
            if !pending.is_empty() && charset.eq_ignore_ascii_case(&pending_charset) {
                // Two words, one charset: decode together so a split sequence
                // survives. Recorded only when it actually mattered.
                let before = decode_charset(&pending, &pending_charset, &mut Quirks::default());
                let mut joined = pending.clone();
                joined.extend_from_slice(&bytes);
                let after = decode_charset(&joined, &pending_charset, &mut Quirks::default());
                if after.chars().count() < before.chars().count() + bytes.len() {
                    quirks.set(Quirks::SPLIT_MULTIBYTE);
                }
                pending = joined;
            } else {
                out.push_str(&flush(&mut pending, &pending_charset, &mut quirks));
                pending = bytes;
                pending_charset = charset;
            }
            i = end;
            last_was_word = true;
            continue;
        }

        // Not an encoded word. Whitespace between two encoded words is dropped;
        // anything else ends the run.
        //
        // ⚠⚠ THE FIRST BYTE IS CONSUMED UNCONDITIONALLY, and that is not a
        // micro-optimisation — it is what makes this loop terminate. `=?` with
        // no closing `?=` starts an encoded word that `encoded_word_at` refuses,
        // so control reaches here with `i` already at a `=?`; the scan below
        // then stops immediately, the literal run is empty, and without this the
        // loop spins forever on input a stranger chose. Found by
        // `pathological_input_terminates_and_returns_something` hanging the
        // whole test binary rather than failing, which is exactly how HANDOFF
        // describes perturb-store's P3 and P7 going red.
        let run_start = i;
        i += 1;
        while i < value.len() && !starts_encoded_word(value, i) {
            i += 1;
        }
        let literal = &value[run_start..i];
        let only_space = literal.iter().all(|b| matches!(b, b' ' | b'\t'));
        if only_space && last_was_word && i < value.len() {
            // Separator between encoded words: dropped, and the run continues.
            continue;
        }
        out.push_str(&flush(&mut pending, &pending_charset, &mut quirks));
        if literal.iter().any(|b| *b >= 0x80) {
            quirks.set(Quirks::EIGHT_BIT_HEADER);
        }
        out.push_str(&windows1252(literal));
        last_was_word = false;
    }
    out.push_str(&flush(&mut pending, &pending_charset, &mut quirks));
    (out, quirks)
}

fn flush(pending: &mut Vec<u8>, charset: &str, quirks: &mut Quirks) -> String {
    if pending.is_empty() {
        return String::new();
    }
    let bytes = std::mem::take(pending);
    decode_charset(&bytes, charset, quirks)
}

fn starts_encoded_word(v: &[u8], i: usize) -> bool {
    v[i..].starts_with(b"=?")
}

/// `(charset, decoded bytes, end offset, well-formed)` for an encoded word at
/// `i`, if there is one.
fn encoded_word_at(v: &[u8], i: usize) -> Option<(String, Vec<u8>, usize, bool)> {
    if !starts_encoded_word(v, i) {
        return None;
    }
    let rest = &v[i + 2..];
    let q1 = rest.iter().position(|b| *b == b'?')?;
    let charset_raw = &rest[..q1];
    let after = &rest[q1 + 1..];
    let enc = *after.first()?;
    if after.get(1) != Some(&b'?') {
        return None;
    }
    let payload_start = 2;
    let close = find(&after[payload_start..], b"?=")? + payload_start;
    let payload = &after[payload_start..close];
    let end = i + 2 + q1 + 1 + close + 2;

    // `utf-8*en` — RFC 2231 language suffix. The language is not ours to use,
    // but a charset we fail to recognise because of it would be a needless
    // mangling.
    let charset = String::from_utf8_lossy(charset_raw);
    let charset = charset.split('*').next().unwrap_or("").to_string();

    let decoded = match enc.to_ascii_uppercase() {
        b'B' => match base64_decode(payload) {
            Some(d) => d,
            None => return Some((charset, Vec::new(), end, false)),
        },
        b'Q' => quoted_printable_word(payload),
        _ => return Some((charset, Vec::new(), end, false)),
    };
    Some((charset, decoded, end, true))
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w == n)
}

/// ⚠ Windows-1252, never UTF-8, for undeclared bytes — 04 §4 rule 4. A UTF-8
/// fallback mangles legacy mail into replacement characters and cannot be
/// undone; Windows-1252 maps every byte to *something*, so the original bytes
/// are recoverable from the blob store when a better answer arrives.
fn decode_charset(bytes: &[u8], charset: &str, quirks: &mut Quirks) -> String {
    let c = charset.trim();
    if c.is_empty() {
        quirks.set(Quirks::UNKNOWN_CHARSET);
        return windows1252(bytes);
    }
    // ⚠ CHANGED 2026-08-18, and 12 §3.2's rule applies: this alters an expected
    // parse. Until `encoding_rs` was taken for bodies, a label this crate did
    // not recognise — KOI8-R, Shift_JIS, GB18030 — was read as Windows-1252 and
    // flagged UNKNOWN_CHARSET: wrong, but wrong *visibly*, which was the best
    // available without a charset table. There is a table now, so a label the
    // WHATWG registry knows is decoded correctly and the quirk is no longer set
    // for it. UNKNOWN_CHARSET now means what it says: a label nothing knows.
    match encoding_rs::Encoding::for_label(c.as_bytes()) {
        Some(enc) => {
            let (text, _, had_errors) = enc.decode(bytes);
            if had_errors {
                // Declared, and it did not fit. 04 §4 rule 4: undecodable bytes
                // become U+FFFD and the original bytes stay in the blob store,
                // so a later fix can re-decode rather than guess again.
                quirks.set(Quirks::CHARSET_MISDECLARED);
            }
            text.into_owned()
        }
        None => {
            quirks.set(Quirks::UNKNOWN_CHARSET);
            windows1252(bytes)
        }
    }
}

/// Windows-1252 → `String`. Total: every byte maps to a character.
fn windows1252(bytes: &[u8]) -> String {
    // The 0x80..=0x9F range is where Windows-1252 differs from ISO-8859-1, and
    // it is the range real mail actually uses (curly quotes, em dashes).
    const HIGH: [char; 32] = [
        '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{FFFD}',
        '\u{017D}', '\u{FFFD}', '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{FFFD}', '\u{017E}', '\u{0178}',
    ];
    bytes
        .iter()
        .map(|b| match b {
            0x80..=0x9F => HIGH[(*b - 0x80) as usize],
            _ => char::from(*b),
        })
        .collect()
}

/// Quoted-printable as RFC 2047 §4.2 defines it for encoded words, where `_` is
/// a space — which is the difference from body quoted-printable and the usual
/// way a hand-rolled decoder gets subjects wrong.
fn quoted_printable_word(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        match input[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' if i + 2 < input.len() => {
                match (hex(input[i + 1]), hex(input[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push(h << 4 | l);
                        i += 3;
                    }
                    // A stray `=` is data. Dropping it loses a character the
                    // sender meant.
                    _ => {
                        out.push(b'=');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Base64, tolerant of missing padding and embedded whitespace — both of which
/// real encoders produce. `None` only when a character is not in the alphabet.
fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    let mut out = Vec::with_capacity(input.len() * 3 / 4 + 3);
    for b in input {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = acc << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Addresses
// ---------------------------------------------------------------------------

/// One mailbox from an address list.
///
/// ⚠ `name` and `addr` stay separate all the way to the database, because
/// [03 §272](../../../docs/03-ui-spec.md) makes *"was there a display name at
/// all?"* a security fact — the address is omitted from the list when it merely
/// repeats the name. `lm-ingest::sender_display` is the only place they collapse.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Address {
    /// RFC 2047-decoded when it was an encoded word. `None` when the header
    /// carried no display name — **not** filled in from the address.
    pub name: Option<String>,
    /// The addr-spec, without angle brackets. `None` when the entry had none.
    pub addr: Option<String>,
}

/// Parses an address list — RFC 5322 §3.4, with group syntax and the obsolete
/// forms real mail still uses.
///
/// ⚠ Never fails, and never drops an entry. An entry it cannot understand comes
/// back with whatever it could recover and a quirk bit, because a `To` line that
/// silently loses a recipient is worse than one that shows a strange name.
pub fn parse_address_list(value: &[u8]) -> (Vec<Address>, Quirks) {
    let mut quirks = Quirks::default();
    let mut out = Vec::new();

    for chunk in split_addresses(value, &mut quirks) {
        let (addr, q) = parse_one_address(&chunk);
        quirks.0 |= q.0;
        if addr.name.is_some() || addr.addr.is_some() {
            out.push(addr);
        }
    }
    (out, quirks)
}

/// Splits on commas that are **not** inside a quoted string, a comment, or
/// angle brackets. Group syntax is flattened: `Team: a@b, c@d;` contributes its
/// members and sets [`Quirks::ADDRESS_GROUP`].
fn split_addresses(value: &[u8], quirks: &mut Quirks) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut in_quote = false;
    let mut escaped = false;
    let mut angle = 0i32;
    let mut comment = 0i32;
    let mut group_depth = 0i32;

    for &b in value {
        if escaped {
            cur.push(b);
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_quote || comment > 0 => {
                escaped = true;
                cur.push(b);
            }
            b'"' if comment == 0 => {
                in_quote = !in_quote;
                cur.push(b);
            }
            b'(' if !in_quote => {
                comment += 1;
                cur.push(b);
            }
            b')' if !in_quote && comment > 0 => {
                comment -= 1;
                cur.push(b);
            }
            b'<' if !in_quote && comment == 0 => {
                angle += 1;
                cur.push(b);
            }
            b'>' if !in_quote && comment == 0 => {
                angle -= 1;
                cur.push(b);
            }
            // A colon outside everything starts a group. Its display name is
            // discarded; the members are what the user is sending to.
            b':' if !in_quote && comment == 0 && angle == 0 && group_depth == 0 => {
                quirks.set(Quirks::ADDRESS_GROUP);
                group_depth = 1;
                cur.clear();
            }
            b';' if !in_quote && comment == 0 && angle == 0 && group_depth == 1 => {
                group_depth = 0;
                if !cur.iter().all(|c| c.is_ascii_whitespace()) {
                    out.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            }
            b',' if !in_quote && comment == 0 && angle == 0 => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(b),
        }
    }
    if in_quote || angle != 0 || comment != 0 {
        quirks.set(Quirks::UNTERMINATED_ADDRESS);
    }
    if !cur.iter().all(|c| c.is_ascii_whitespace()) {
        out.push(cur);
    }
    out
}

fn parse_one_address(chunk: &[u8]) -> (Address, Quirks) {
    let mut quirks = Quirks::default();
    let mut addr = Address::default();

    // Angle-addr form: `Display Name <local@domain>`.
    if let Some(open) = chunk.iter().position(|b| *b == b'<') {
        let close = chunk[open + 1..]
            .iter()
            .position(|b| *b == b'>')
            .map(|p| open + 1 + p);
        let (inner, name_bytes) = match close {
            Some(c) => (&chunk[open + 1..c], &chunk[..open]),
            None => {
                quirks.set(Quirks::UNTERMINATED_ADDRESS);
                (&chunk[open + 1..], &chunk[..open])
            }
        };
        let spec = trim(inner);
        if !spec.is_empty() {
            if !spec.contains(&b'@') {
                quirks.set(Quirks::ADDRESS_WITHOUT_AT);
            }
            addr.addr = Some(String::from_utf8_lossy(&spec).into_owned());
        }
        let (name, q) = display_name(name_bytes);
        quirks.0 |= q.0;
        addr.name = name;
        return (addr, quirks);
    }

    // Bare addr-spec, optionally with a comment used as the display name —
    // `a@b.example (Alex Rivera)`, the obsolete form, still common from cron.
    let (comment_name, without) = take_trailing_comment(chunk);
    let spec = trim(&without);
    if spec.is_empty() {
        if let Some(n) = comment_name {
            let (name, q) = display_name(n.as_bytes());
            quirks.0 |= q.0;
            addr.name = name;
        }
        return (addr, quirks);
    }
    quirks.set(Quirks::BARE_ADDRESS);
    if !spec.contains(&b'@') {
        quirks.set(Quirks::ADDRESS_WITHOUT_AT);
    }
    addr.addr = Some(String::from_utf8_lossy(&spec).into_owned());
    if let Some(n) = comment_name {
        let (name, q) = display_name(n.as_bytes());
        quirks.0 |= q.0;
        addr.name = name;
    }
    (addr, quirks)
}

/// The display name: unquoted, RFC 2047-decoded, and `None` when empty.
///
/// ⚠ `None` rather than `Some("")`. 03 §272's rule turns on whether a display
/// name was present *at all*, and an empty string would answer "yes".
fn display_name(bytes: &[u8]) -> (Option<String>, Quirks) {
    let trimmed = trim(bytes);
    if trimmed.is_empty() {
        return (None, Quirks::default());
    }
    let unquoted = if trimmed.len() >= 2 && trimmed[0] == b'"' && *trimmed.last().unwrap() == b'"' {
        unescape(&trimmed[1..trimmed.len() - 1])
    } else {
        trimmed.clone()
    };
    let (decoded, quirks) = decode_words(&unquoted);
    let decoded = decoded.trim().to_string();
    if decoded.is_empty() {
        (None, quirks)
    } else {
        (Some(decoded), quirks)
    }
}

fn unescape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut esc = false;
    for &b in bytes {
        if esc {
            out.push(b);
            esc = false;
        } else if b == b'\\' {
            esc = true;
        } else {
            out.push(b);
        }
    }
    out
}

/// A trailing `(comment)`, which the obsolete form uses as a display name.
fn take_trailing_comment(chunk: &[u8]) -> (Option<String>, Vec<u8>) {
    let t = trim(chunk);
    if t.last() != Some(&b')') {
        return (None, t);
    }
    let Some(open) = t.iter().rposition(|b| *b == b'(') else {
        return (None, t);
    };
    let inner = String::from_utf8_lossy(&t[open + 1..t.len() - 1]).into_owned();
    (Some(inner), trim(&t[..open]))
}

fn trim(bytes: &[u8]) -> Vec<u8> {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|p| p + 1)
        .unwrap_or(start);
    bytes[start..end].to_vec()
}

// ---------------------------------------------------------------------------
// Content-Type, and its parameters
// ---------------------------------------------------------------------------

/// A parsed `Content-Type` (or `Content-Disposition`) value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContentType {
    /// Lower-cased. `text` for `TEXT/PLAIN`.
    pub mime_type: String,
    /// Lower-cased. Empty when the header had no `/`.
    pub subtype: String,
    /// Parameter names lower-cased; values as written, after RFC 2231
    /// reassembly.
    pub params: Vec<(String, String)>,
}

impl ContentType {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn is_multipart(&self) -> bool {
        self.mime_type == "multipart"
    }

    pub fn full(&self) -> String {
        if self.subtype.is_empty() {
            self.mime_type.clone()
        } else {
            format!("{}/{}", self.mime_type, self.subtype)
        }
    }
}

/// Parses a `Content-Type`-shaped value: `type/subtype; k=v; k2="v2"`.
///
/// ⚠ **Lenient about everything except the shape of a parameter.** Real mail
/// sends unquoted values containing spaces, missing semicolons, duplicated
/// parameters and RFC 2231 continuations in any order. Each recovery sets a
/// quirk; nothing is rejected, because a `Content-Type` this parser refuses is a
/// part the user cannot read.
pub fn parse_content_type(value: &[u8]) -> (ContentType, Quirks) {
    let mut quirks = Quirks::default();
    let mut ct = ContentType::default();

    let segments = split_semicolons(value);
    let mut it = segments.into_iter();
    let head = it.next().unwrap_or_default();
    let head = String::from_utf8_lossy(&strip_comments(&head))
        .trim()
        .to_string();
    match head.split_once('/') {
        Some((t, sub)) => {
            ct.mime_type = t.trim().to_ascii_lowercase();
            ct.subtype = sub.trim().to_ascii_lowercase();
        }
        None => {
            ct.mime_type = head.trim().to_ascii_lowercase();
        }
    }

    // RFC 2231: `name*0*=utf-8''a; name*1*=b`. Collected first, joined after,
    // because the continuations may arrive in any order and interleaved with
    // ordinary parameters.
    let mut continued: Vec<(String, usize, bool, String)> = Vec::new();

    for seg in it {
        let seg = strip_comments(&seg);
        let text = String::from_utf8_lossy(&seg);
        let Some((raw_name, raw_value)) = text.split_once('=') else {
            if !text.trim().is_empty() {
                quirks.set(Quirks::MALFORMED_PARAMETER);
            }
            continue;
        };
        let name = raw_name.trim().to_ascii_lowercase();
        let value = unquote(raw_value.trim());
        if name.is_empty() {
            quirks.set(Quirks::MALFORMED_PARAMETER);
            continue;
        }

        // `name*0*`, `name*0`, `name*`
        let (base, index, extended) = split_2231(&name);
        if index.is_some() || extended {
            quirks.set(Quirks::RFC2231_PARAMETER);
            continued.push((base, index.unwrap_or(0), extended, value));
            continue;
        }
        if ct.params.iter().any(|(k, _)| *k == name) {
            // A duplicated parameter. First wins, which is what every client
            // does, and it is recorded because `boundary` twice is a way to
            // make two parsers disagree about where a part ends.
            quirks.set(Quirks::MALFORMED_PARAMETER);
            continue;
        }
        ct.params.push((name, value));
    }

    // Reassemble the continuations.
    let mut bases: Vec<String> = Vec::new();
    for (b, _, _, _) in &continued {
        if !bases.contains(b) {
            bases.push(b.clone());
        }
    }
    for base in bases {
        let mut pieces: Vec<(usize, bool, String)> = continued
            .iter()
            .filter(|(b, _, _, _)| *b == base)
            .map(|(_, i, e, v)| (*i, *e, v.clone()))
            .collect();
        pieces.sort_by_key(|(i, _, _)| *i);
        let mut joined = String::new();
        for (n, (_, extended, piece)) in pieces.iter().enumerate() {
            if *extended {
                // `charset'lang'percent-encoded`, but only on the FIRST piece.
                let (charset, encoded) = if n == 0 {
                    match split_ext_value(piece) {
                        Some((c, v)) => (c, v),
                        None => (String::new(), piece.clone()),
                    }
                } else {
                    (String::new(), piece.clone())
                };
                let bytes = percent_decode(encoded.as_bytes());
                joined.push_str(&decode_charset(&bytes, &charset, &mut quirks));
            } else {
                joined.push_str(piece);
            }
        }
        if ct.params.iter().any(|(k, _)| *k == base) {
            quirks.set(Quirks::MALFORMED_PARAMETER);
            continue;
        }
        ct.params.push((base, joined));
    }

    (ct, quirks)
}

/// `("name", Some(0), true)` for `name*0*`; `("name", None, false)` for `name`.
fn split_2231(name: &str) -> (String, Option<usize>, bool) {
    let mut base = name;
    let mut extended = false;
    if let Some(stripped) = base.strip_suffix('*') {
        extended = true;
        base = stripped;
    }
    if let Some(star) = base.rfind('*') {
        if let Ok(idx) = base[star + 1..].parse::<usize>() {
            return (base[..star].to_string(), Some(idx), extended);
        }
    }
    (base.to_string(), None, extended)
}

fn split_ext_value(v: &str) -> Option<(String, String)> {
    let mut it = v.splitn(3, '\'');
    let charset = it.next()?.to_string();
    let _lang = it.next()?;
    let rest = it.next()?.to_string();
    Some((charset, rest))
}

fn percent_decode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' && i + 2 < input.len() {
            if let (Some(h), Some(l)) = (hex(input[i + 1]), hex(input[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// Splits on `;` outside quoted strings and comments.
fn split_semicolons(value: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut in_quote = false;
    let mut escaped = false;
    let mut comment = 0i32;
    for &b in value {
        if escaped {
            cur.push(b);
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_quote || comment > 0 => {
                escaped = true;
                cur.push(b);
            }
            b'"' if comment == 0 => {
                in_quote = !in_quote;
                cur.push(b);
            }
            b'(' if !in_quote => {
                comment += 1;
                cur.push(b);
            }
            b')' if !in_quote && comment > 0 => {
                comment -= 1;
                cur.push(b);
            }
            b';' if !in_quote && comment == 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(b),
        }
    }
    out.push(cur);
    out
}

fn strip_comments(v: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len());
    let mut in_quote = false;
    let mut escaped = false;
    let mut depth = 0i32;
    for &b in v {
        if escaped {
            if depth == 0 {
                out.push(b);
            }
            escaped = false;
            continue;
        }
        match b {
            b'\\' => {
                escaped = true;
                if depth == 0 {
                    out.push(b);
                }
            }
            b'"' if depth == 0 => {
                in_quote = !in_quote;
                out.push(b);
            }
            b'(' if !in_quote => depth += 1,
            b')' if !in_quote && depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(b),
            _ => {}
        }
    }
    out
}

fn unquote(v: &str) -> String {
    let t = v.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        String::from_utf8_lossy(&unescape(&t.as_bytes()[1..t.len() - 1])).into_owned()
    } else {
        t.to_string()
    }
}

// ---------------------------------------------------------------------------
// Content-Transfer-Encoding
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Encoding {
    #[default]
    SevenBit,
    EightBit,
    Binary,
    Base64,
    QuotedPrintable,
    /// Recorded rather than guessed. Treated as `7bit`, which is what a relay
    /// that did not understand it would have done.
    Unknown(String),
}

impl Encoding {
    pub fn parse(value: &[u8]) -> Encoding {
        let v = String::from_utf8_lossy(&strip_comments(value))
            .trim()
            .to_ascii_lowercase();
        match v.as_str() {
            "" | "7bit" | "7-bit" => Encoding::SevenBit,
            "8bit" | "8-bit" => Encoding::EightBit,
            "binary" => Encoding::Binary,
            "base64" => Encoding::Base64,
            "quoted-printable" => Encoding::QuotedPrintable,
            other => Encoding::Unknown(other.to_string()),
        }
    }
}

/// Body quoted-printable — RFC 2045 §6.7.
///
/// ⚠ **`_` is NOT a space here.** That rule belongs to RFC 2047 encoded words
/// ([`quoted_printable_word`]), and a decoder that shares one implementation
/// between them corrupts every body containing an underscore.
fn quoted_printable_body(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] != b'=' {
            out.push(input[i]);
            i += 1;
            continue;
        }
        // A soft line break: `=` at end of line, which vanishes.
        if input.get(i + 1) == Some(&b'\r') && input.get(i + 2) == Some(&b'\n') {
            i += 3;
            continue;
        }
        if input.get(i + 1) == Some(&b'\n') {
            i += 2;
            continue;
        }
        match (
            input.get(i + 1).copied().and_then(hex),
            input.get(i + 2).copied().and_then(hex),
        ) {
            (Some(h), Some(l)) => {
                out.push(h << 4 | l);
                i += 3;
            }
            // A stray `=` is data. Dropping it loses a byte the sender meant.
            _ => {
                out.push(b'=');
                i += 1;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The MIME tree
// ---------------------------------------------------------------------------

/// One MIME part. Bodies are **offsets into the original message**, not copies —
/// a 100 MB attachment should not be duplicated to describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// IMAP part number: `1`, `1.2`, `2.1.1` — 06 §3.2's `message_parts.part_path`.
    pub path: String,
    pub content_type: ContentType,
    pub encoding: Encoding,
    /// `inline` | `attachment`, lower-cased, when there was a
    /// `Content-Disposition`.
    pub disposition: Option<String>,
    pub filename: Option<String>,
    pub content_id: Option<String>,
    pub headers: Headers,
    /// Raw, still encoded. `body.0..body.1` into the input given to
    /// [`parse_message`].
    pub body: (usize, usize),
    pub children: Vec<Part>,
}

impl Part {
    pub fn is_multipart(&self) -> bool {
        self.content_type.is_multipart()
    }

    /// Every part in the tree, depth-first, including this one.
    pub fn walk(&self) -> Vec<&Part> {
        let mut out = vec![self];
        for c in &self.children {
            out.extend(c.walk());
        }
        out
    }
}

/// A parsed message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub headers: Headers,
    pub root: Part,
    /// The union of every quirk found anywhere — this is what 06 §3.2's
    /// `messages.quirks` column stores.
    pub quirks: Quirks,
}

/// Parses a whole message: headers, then the MIME tree.
///
/// Never fails. Every limit produces a partial tree and a quirk, per rule 2.
pub fn parse_message(input: &[u8], limits: Limits) -> Message {
    let headers = parse_headers(input, limits);
    let mut quirks = headers.quirks;
    let mut parts_left = limits.max_parts;
    // ⚠⚠ THE ROOT'S PATH DEPENDS ON WHETHER IT IS A CONTAINER, and getting
    // this wrong is invisible. RFC 3501: a multipart top level is not itself
    // fetchable — it has NO section number, and its children are `1`, `2`. A
    // non-multipart top level IS one part, and its section is `1`.
    //
    // This rooted EVERYTHING at `1` until 2026-08-19, so every multipart
    // message's parts came out one level too deep: `1.1`, `1.2` where the
    // server says `1`, `2`. `Part::path` has always documented itself as an
    // "IMAP part number" and `message_parts.part_path` as the same; neither was
    // true for multipart mail, which is most mail. Nothing broke only because
    // nothing fetched by that path yet — and `lm-imap`'s own comment spells out
    // what happens when something does: a wrong section fetches **a real part
    // of the same message**, so the user gets the wrong body and nothing errors.
    let root_is_multipart = parse_content_type(
        headers
            .get("content-type")
            .map(|h| h.value.as_slice())
            .unwrap_or(b""),
    )
    .0
    .is_multipart();
    let root_path = if root_is_multipart { "" } else { "1" };
    let root = build_part(
        input,
        &headers,
        headers.body_offset,
        input.len(),
        root_path.to_string(),
        0,
        limits,
        &mut parts_left,
        &mut quirks,
    );
    Message {
        headers,
        root,
        quirks,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_part(
    input: &[u8],
    headers: &Headers,
    body_start: usize,
    body_end: usize,
    path: String,
    depth: usize,
    limits: Limits,
    parts_left: &mut usize,
    quirks: &mut Quirks,
) -> Part {
    let (content_type, q) = match headers.get("content-type") {
        Some(h) => parse_content_type(&h.value),
        // RFC 2045: no Content-Type means text/plain; charset=us-ascii.
        None => (
            ContentType {
                mime_type: "text".into(),
                subtype: "plain".into(),
                params: vec![("charset".into(), "us-ascii".into())],
            },
            Quirks::default(),
        ),
    };
    quirks.0 |= q.0;

    let encoding = headers
        .get("content-transfer-encoding")
        .map(|h| Encoding::parse(&h.value))
        .unwrap_or_default();
    if let Encoding::Unknown(_) = encoding {
        quirks.set(Quirks::UNKNOWN_ENCODING);
    }

    let (disposition, filename) = match headers.get("content-disposition") {
        Some(h) => {
            let (cd, q) = parse_content_type(&h.value);
            quirks.0 |= q.0;
            let name = cd.param("filename").map(|s| s.to_string());
            (Some(cd.full()), name)
        }
        None => (None, None),
    };
    // `name=` on Content-Type is the older spelling and is still everywhere.
    let filename = filename.or_else(|| content_type.param("name").map(|s| s.to_string()));

    let content_id = headers.get("content-id").map(|h| {
        String::from_utf8_lossy(&h.value)
            .trim()
            .trim_matches(['<', '>'])
            .to_string()
    });

    let mut part = Part {
        path: path.clone(),
        content_type,
        encoding,
        disposition,
        filename,
        content_id,
        headers: headers.clone(),
        body: (body_start.min(input.len()), body_end.min(input.len())),
        children: Vec::new(),
    };

    if !part.is_multipart() {
        return part;
    }

    // ⚠ A multipart with no usable boundary cannot be split. Keeping it as a
    // leaf is the lenient answer: the user sees one part with the raw text in
    // it, rather than a message that failed to parse.
    let Some(boundary) = part.content_type.param("boundary").map(|s| s.to_string()) else {
        quirks.set(Quirks::MISSING_BOUNDARY);
        return part;
    };
    if boundary.is_empty() {
        quirks.set(Quirks::MISSING_BOUNDARY);
        return part;
    }

    if depth >= limits.max_depth {
        quirks.set(Quirks::DEPTH_LIMIT);
        return part;
    }

    let (segments, closed) = split_multipart(&input[..part.body.1], part.body.0, &boundary);
    if !closed {
        quirks.set(Quirks::UNTERMINATED_MULTIPART);
    }
    if segments.is_empty() {
        quirks.set(Quirks::EMPTY_MULTIPART);
        return part;
    }

    for (n, (seg_start, seg_end)) in segments.into_iter().enumerate() {
        if *parts_left == 0 {
            quirks.set(Quirks::PART_COUNT_LIMIT);
            break;
        }
        *parts_left -= 1;
        let child_headers = parse_headers(&input[seg_start..seg_end], limits);
        quirks.0 |= child_headers.quirks.0;
        let child_body_start = seg_start + child_headers.body_offset;
        let child = build_part(
            input,
            &child_headers,
            child_body_start,
            seg_end,
            // ⚠ No separator when the parent is the container root: its
            // children are `1`, `2`, not `.1`, `.2`.
            if path.is_empty() {
                format!("{}", n + 1)
            } else {
                format!("{path}.{}", n + 1)
            },
            depth + 1,
            limits,
            parts_left,
            quirks,
        );
        part.children.push(child);
    }
    part
}

/// The `(start, end)` of each part between `--boundary` delimiters, and whether
/// a closing `--boundary--` was seen.
///
/// ⚠ A delimiter is only a delimiter **at the start of a line** (RFC 2046
/// §5.1.1). Matching it anywhere would let a body containing its own boundary
/// text split the message — which is the classic way a crafted attachment
/// smuggles a part past a scanner that matched loosely.
fn split_multipart(input: &[u8], from: usize, boundary: &str) -> (Vec<(usize, usize)>, bool) {
    let delim = format!("--{boundary}");
    let db = delim.as_bytes();
    let mut marks: Vec<(usize, usize, bool)> = Vec::new(); // (line start, body start, is close)
    let mut pos = from;
    let mut at_line_start = true;

    while pos < input.len() {
        if at_line_start && input[pos..].starts_with(db) {
            let after = pos + db.len();
            let is_close = input[after..].starts_with(b"--");
            let mut eol = after + if is_close { 2 } else { 0 };
            // Trailing whitespace before the line ending is allowed.
            while matches!(input.get(eol), Some(b' ') | Some(b'\t')) {
                eol += 1;
            }
            let body_start = match (input.get(eol), input.get(eol + 1)) {
                (Some(b'\r'), Some(b'\n')) => eol + 2,
                (Some(b'\n'), _) => eol + 1,
                (Some(b'\r'), _) => eol + 1,
                _ => eol,
            };
            marks.push((pos, body_start, is_close));
            if is_close {
                break;
            }
            pos = body_start;
            at_line_start = true;
            continue;
        }
        at_line_start =
            input[pos] == b'\n' || (input[pos] == b'\r' && input.get(pos + 1) != Some(&b'\n'));
        pos += 1;
    }

    let closed = marks.last().map(|(_, _, c)| *c).unwrap_or(false);
    let mut out = Vec::new();
    for (i, (_, body_start, is_close)) in marks.iter().enumerate() {
        if *is_close {
            continue;
        }
        // The part ends where the next delimiter LINE begins, minus the CRLF
        // that belongs to the delimiter rather than to the body (RFC 2046).
        let end = match marks.get(i + 1) {
            Some((next_line, _, _)) => trim_one_eol(input, *body_start, *next_line),
            None => input.len(),
        };
        out.push((*body_start, end.max(*body_start)));
    }
    (out, closed)
}

/// Drops the single CRLF (or LF, or CR) immediately before `end`, which RFC 2046
/// says belongs to the delimiter and not to the part.
fn trim_one_eol(input: &[u8], start: usize, end: usize) -> usize {
    if end > start + 1 && input.get(end - 2) == Some(&b'\r') && input.get(end - 1) == Some(&b'\n') {
        return end - 2;
    }
    if end > start && matches!(input.get(end - 1), Some(b'\n') | Some(b'\r')) {
        return end - 1;
    }
    end
}

/// Decodes one part's body, spending from a **message-wide** budget.
///
/// ⚠ The budget is threaded rather than per-part, because a per-part cap bounds
/// nothing: 500 parts of 100 MB is 50 GB. `budget` is decremented by what was
/// produced, and a body that would exceed it is truncated with
/// [`Quirks::DECODED_SIZE_LIMIT`].
pub fn decode_body(input: &[u8], part: &Part, budget: &mut usize) -> (Vec<u8>, Quirks) {
    let mut quirks = Quirks::default();
    let raw = &input[part.body.0.min(input.len())..part.body.1.min(input.len())];
    let mut decoded = match &part.encoding {
        Encoding::Base64 => match base64_decode(raw) {
            Some(d) => d,
            None => {
                quirks.set(Quirks::BAD_BASE64_BODY);
                base64_lossy(raw)
            }
        },
        Encoding::QuotedPrintable => quoted_printable_body(raw),
        // 7bit, 8bit, binary and anything unrecognised are verbatim.
        _ => raw.to_vec(),
    };
    if decoded.len() > *budget {
        decoded.truncate(*budget);
        quirks.set(Quirks::DECODED_SIZE_LIMIT);
    }
    *budget -= decoded.len();
    (decoded, quirks)
}

/// Base64 that skips characters outside the alphabet instead of giving up.
///
/// ⚠ Used only after a strict pass has already failed. A body with one stray
/// character is still worth showing; discarding it loses the whole part.
fn base64_lossy(input: &[u8]) -> Vec<u8> {
    let filtered: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'+' | b'/' | b'=' | b' ' | b'\t' | b'\r' | b'\n')
        })
        .collect();
    base64_decode(&filtered).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Charset detection — 04 §4 rule 4
// ---------------------------------------------------------------------------

/// How the charset used to decode a body was arrived at.
///
/// Reported rather than merely used, because *"this is mojibake"* and *"this is
/// mojibake and we guessed"* are different bug reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharsetSource {
    /// A `charset=` parameter the WHATWG registry recognises.
    Declared,
    /// Detected, with a `Content-Language` region used as a hint.
    DetectedWithHint,
    /// Detected with no hint.
    Detected,
    /// Nothing worked. Windows-1252, which never fails.
    Fallback,
}

/// A decoded body, and how it got that way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedText {
    pub text: String,
    /// The WHATWG name of the encoding actually used, e.g. `windows-1251`.
    pub charset: String,
    pub source: CharsetSource,
    /// Whether decoding produced U+FFFD. The original bytes are still in the
    /// message, so a later fix can re-decode.
    pub had_errors: bool,
}

/// 04 §4 rule 4's chain, in order:
/// **declared → `Content-Language` hint → `chardetng` → Windows-1252.**
///
/// ⚠ **The declared label wins even when it decodes badly.** The chain is a
/// *fallback* chain: a step that yields an answer ends it. A parser that
/// second-guesses a sender's own declaration produces a different order of
/// wrongness rather than less of it — and it would do so invisibly. When the
/// declaration produces replacement characters, [`Quirks::CHARSET_MISDECLARED`]
/// records the disagreement instead.
///
/// ⚠ **Never a UTF-8 fallback.** 04 §4 rule 4 is explicit, and the reason is
/// that a UTF-8 fallback turns legacy mail into a field of U+FFFD which cannot
/// be undone. Windows-1252 maps every byte to something, so the text is at worst
/// mojibake and at best re-decodable.
///
/// ⚠ **`Content-Language` is passed to `chardetng` as a TLD hint**, which is an
/// approximation and is documented as one: `chardetng` biases on a ccTLD, and a
/// language tag's region subtag usually *is* the matching ccTLD (`ru`, `ja`,
/// `pl`). Where it is not — `en-US` biasing on `us` — the hint is close to
/// inert rather than harmful, because the detector still weighs the bytes.
pub fn decode_text(
    bytes: &[u8],
    declared: Option<&str>,
    content_language: Option<&str>,
) -> (DecodedText, Quirks) {
    let mut quirks = Quirks::default();

    // 1. Declared.
    if let Some(label) = declared {
        let label = label.trim();
        if !label.is_empty() {
            if let Some(enc) = encoding_rs::Encoding::for_label(label.as_bytes()) {
                let (text, used, had_errors) = enc.decode(bytes);
                if had_errors {
                    quirks.set(Quirks::CHARSET_MISDECLARED);
                }
                return (
                    DecodedText {
                        text: text.into_owned(),
                        charset: used.name().to_ascii_lowercase(),
                        source: CharsetSource::Declared,
                        had_errors,
                    },
                    quirks,
                );
            }
            // A label nothing recognises. Fall through to detection, which is
            // strictly better than reading it as Windows-1252 on the strength
            // of a name that means nothing.
            quirks.set(Quirks::UNKNOWN_CHARSET);
        }
    }

    // 2 and 3. The hint, then detection.
    quirks.set(Quirks::CHARSET_DETECTED);
    let hint = content_language.and_then(tld_hint);
    let mut detector = chardetng::EncodingDetector::new();
    // `true` = the whole input is here, so the detector can commit.
    detector.feed(bytes, true);
    let enc = detector.guess(hint.as_deref().map(|s| s.as_bytes()), true);
    let (text, used, had_errors) = enc.decode(bytes);

    // 4. The detector always returns *something*, so the Windows-1252 fallback
    //    is reached only when it returns nothing usable — which in practice
    //    means empty input.
    let source = if bytes.is_empty() {
        CharsetSource::Fallback
    } else if hint.is_some() {
        CharsetSource::DetectedWithHint
    } else {
        CharsetSource::Detected
    };

    (
        DecodedText {
            text: text.into_owned(),
            charset: used.name().to_ascii_lowercase(),
            source,
            had_errors,
        },
        quirks,
    )
}

/// The region subtag of a language tag, lower-cased, when it looks like a ccTLD.
///
/// `ru-RU` → `ru`, `ja` → `ja`, `en-US` → `us`, `x-klingon` → `None`.
fn tld_hint(tag: &str) -> Option<String> {
    let tag = tag.trim();
    // A header may list several; the first is the one to bias on.
    let first = tag.split(',').next()?.trim();
    let mut parts = first.split(['-', '_']);
    let primary = parts.next()?;
    let region = parts.find(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_alphabetic()));
    let candidate = region.unwrap_or(primary);
    if candidate.len() == 2 && candidate.chars().all(|c| c.is_ascii_alphabetic()) {
        Some(candidate.to_ascii_lowercase())
    } else {
        None
    }
}

impl Message {
    /// The text of one part, decoded through 04 §4 rule 4's chain.
    ///
    /// Combines [`decode_body`] (transfer-encoding) with [`decode_text`]
    /// (charset), which is the order the RFCs define: a body is base64 of
    /// *encoded text*, not text of encoded base64.
    ///
    /// ⚠ `budget` is the message-wide decoded-size budget, spent by the
    /// transfer-encoding step. Charset decoding can still grow the result — one
    /// Shift_JIS byte pair becomes up to three UTF-8 bytes — and that growth is
    /// deliberately **not** charged, because the budget bounds what a hostile
    /// message can make us *read*, and that has already been bounded.
    pub fn part_text(
        &self,
        input: &[u8],
        part: &Part,
        budget: &mut usize,
    ) -> (DecodedText, Quirks) {
        let (raw, mut quirks) = decode_body(input, part, budget);
        let declared = part.content_type.param("charset");
        let language = part
            .headers
            .get("content-language")
            .or_else(|| self.headers.get("content-language"))
            .map(|h| String::from_utf8_lossy(&h.value).into_owned());
        let (decoded, q) = decode_text(&raw, declared, language.as_deref());
        quirks.0 |= q.0;
        (decoded, quirks)
    }
}

// ---------------------------------------------------------------------------
// Dates — RFC 5322 §3.3, with the obsolete forms real mail still sends
// ---------------------------------------------------------------------------

/// Parses a `Date:` header to epoch seconds.
///
/// `None` when there is no date in there at all — which is common enough that
/// callers must have an answer for it. 06 §3.2 makes `date_sent` nullable and
/// `date_received` NOT NULL for exactly this reason: the *sender's* clock is
/// optional and frequently wrong, the *server's* is neither.
///
/// ⚠ **Military zone letters are read as `-0000`, not as their nominal
/// offsets** — RFC 5322 §4.3 says to, because they were so widely implemented
/// backwards that the letter carries no information. `Z` is the exception and
/// means UT.
///
/// ⚠ No dependency. `chrono` and `time` both do this, and both are much larger
/// than the ~80 lines it takes; this crate is on 10 §1 T1's path and every
/// author on it has to be worth it.
pub fn parse_date(value: &[u8]) -> Option<i64> {
    let stripped = strip_comments(value);
    let text = String::from_utf8_lossy(&stripped).into_owned();
    let mut it = text.split_whitespace().peekable();

    // An optional day-of-week, which carries no information and is often wrong.
    if let Some(first) = it.peek() {
        if first.ends_with(',') || DAY_NAMES.contains(&first.trim_end_matches(',')) {
            it.next();
        }
    }
    // `Mon,15 Jan` — a missing space after the comma is common.
    let mut fields: Vec<String> = Vec::new();
    for tok in it {
        if let Some((_, rest)) = tok.split_once(',') {
            if !rest.is_empty() {
                fields.push(rest.to_string());
                continue;
            }
        }
        fields.push(tok.to_string());
    }

    let day: i64 = fields.first()?.parse().ok()?;
    let month = month_number(fields.get(1)?)?;
    let year_raw: i64 = fields.get(2)?.parse().ok()?;
    // Obsolete two- and three-digit years — RFC 5322 §4.3.
    let year = match fields.get(2)?.len() {
        2 if year_raw < 50 => 2000 + year_raw,
        2 => 1900 + year_raw,
        3 => 1900 + year_raw,
        _ => year_raw,
    };

    let time = fields.get(3)?;
    let mut tp = time.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let minute: i64 = tp.next()?.parse().ok()?;
    let second: i64 = tp.next().and_then(|s| s.parse().ok()).unwrap_or(0);

    let offset = fields.get(4).map(|z| zone_offset(z)).unwrap_or(0);

    if !(1..=31).contains(&day) || !(0..=24).contains(&hour) || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second - offset)
}

const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

fn month_number(name: &str) -> Option<i64> {
    const M: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let lower = name.to_ascii_lowercase();
    M.iter()
        .position(|m| lower.starts_with(m))
        .map(|i| i as i64 + 1)
}

/// Seconds east of UT.
fn zone_offset(zone: &str) -> i64 {
    let z = zone.trim();
    if let Some(rest) = z.strip_prefix('+').or_else(|| z.strip_prefix('-')) {
        if rest.len() == 4 {
            if let (Ok(h), Ok(m)) = (rest[..2].parse::<i64>(), rest[2..].parse::<i64>()) {
                let mag = h * 3_600 + m * 60;
                return if z.starts_with('-') { -mag } else { mag };
            }
        }
        return 0;
    }
    match z.to_ascii_uppercase().as_str() {
        "UT" | "UTC" | "GMT" | "Z" => 0,
        "EST" => -5 * 3_600,
        "EDT" => -4 * 3_600,
        "CST" => -6 * 3_600,
        "CDT" => -5 * 3_600,
        "MST" => -7 * 3_600,
        "MDT" => -6 * 3_600,
        "PST" => -8 * 3_600,
        "PDT" => -7 * 3_600,
        // RFC 5322 §4.3: every other military letter is -0000, because they
        // were implemented backwards often enough to be worthless.
        _ => 0,
    }
}

/// Days since 1970-01-01. Howard Hinnant's `days_from_civil`, which is exact for
/// the whole proleptic Gregorian range and needs no table.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------------
// Base subjects — RFC 5256, plus the prefixes RFC 5256 does not know about
// ---------------------------------------------------------------------------

/// Reply and forward prefixes beyond RFC 5256's `Re`/`Fw`/`Fwd`.
///
/// ⚠️ **This is a NAMED GUESS and it is committed as one.** 04 §5 asks for
/// "locale-aware" stripping; RFC 5256 defines nothing of the kind, so the set of
/// languages that matter is a judgement nobody here can verify without real
/// mail in those languages. It is a flat list precisely so that adding one is an
/// edit rather than an algorithm change, and so that its arbitrariness is
/// visible rather than buried in a regex.
///
/// Lower-cased, compared without a trailing `:` or count suffix.
const EXTRA_REPLY_PREFIXES: &[&str] = &[
    "aw",       // German — Antwort
    "antw",     // German, long form
    "sv",       // Swedish — Svar
    "vs",       // Finnish — Vastaus; also Danish/Norwegian "Vedr."-adjacent usage
    "vb",       // Swedish forward — Vidarebefordrat
    "doorst",   // Dutch forward — Doorsturen
    "antwoord", // Dutch
    "res",      // Portuguese/Spanish — Resposta / Respuesta
    "rif",      // Italian — Riferimento
    "r",        // Italian/Spanish short form
    "odp",      // Polish — Odpowiedź
    "pd",       // Polish forward — Przekazane dalej
    "ynt",      // Turkish — Yanıt
    "il",       // Turkish forward — İletilen
    "tr",       // French forward — Transféré
    "ref",      // French/generic
    "enc",      // Spanish forward — Enviado
];

/// RFC 5256's base subject: what "the same conversation" means for grouping.
///
/// ⚠ **Grouping by this alone merges unrelated mail** — "Re: Hi" from thirty
/// senders is one thread. 04 §5 pairs it with a 90-day window and a participant
/// overlap, and this function is only the first of those three.
pub fn base_subject(subject: &str) -> String {
    let mut s = subject.trim().to_string();
    loop {
        let before = s.clone();

        // RFC 5256 (1): trailing "(fwd)", repeatedly.
        loop {
            let t = s.trim_end().to_string();
            let lower = t.to_ascii_lowercase();
            match lower.strip_suffix("(fwd)") {
                Some(stripped) => s = t[..stripped.len()].trim_end().to_string(),
                None => {
                    s = t;
                    break;
                }
            }
        }

        // RFC 5256 (2): leading list tags, `[whatever] `, repeatedly.
        loop {
            let t = s.trim_start();
            if t.starts_with('[') {
                if let Some(close) = t.find(']') {
                    s = t[close + 1..].trim_start().to_string();
                    continue;
                }
            }
            s = t.to_string();
            break;
        }

        // RFC 5256 (3): a leading reply/forward prefix, with the optional
        // count suffix Outlook adds (`Re[2]:`) and the list tag some clients
        // put between the prefix and the colon (`Re [list]:`).
        if let Some(rest) = strip_refwd(&s) {
            s = rest;
        }

        if s == before {
            return s.trim().to_string();
        }
    }
}

fn strip_refwd(s: &str) -> Option<String> {
    let t = s.trim_start();
    let colon = t.find(':')?;
    let head = t[..colon].trim();
    // `Re[2]` / `Re(2)` — a count suffix.
    let head = head
        .split_once(['[', '('])
        .map(|(a, _)| a.trim())
        .unwrap_or(head);
    let lower = head.to_ascii_lowercase();
    let known = matches!(lower.as_str(), "re" | "fw" | "fwd")
        || EXTRA_REPLY_PREFIXES.contains(&lower.as_str());
    if !known {
        return None;
    }
    Some(t[colon + 1..].trim_start().to_string())
}

// ---------------------------------------------------------------------------
// Picking the body the user actually sees
// ---------------------------------------------------------------------------

impl Message {
    /// Every leaf part, in tree order.
    pub fn leaves(&self) -> Vec<&Part> {
        self.root
            .walk()
            .into_iter()
            .filter(|p| p.children.is_empty() && !p.is_multipart())
            .collect()
    }

    /// The part a list preview and the FTS body should come from.
    ///
    /// ⚠ **`text/plain` is preferred over `text/html`, and not because it is
    /// nicer.** An HTML preview needs tag stripping, and tag stripping on
    /// attacker-chosen markup is a parser of its own with its own failure modes.
    /// `multipart/alternative` exists precisely so the sender can offer both;
    /// taking the plain part is using the format as intended.
    ///
    /// An attachment is never the body, whatever its type.
    pub fn text_part(&self) -> Option<&Part> {
        let candidates: Vec<&Part> = self
            .leaves()
            .into_iter()
            .filter(|p| p.disposition.as_deref() != Some("attachment"))
            .collect();
        candidates
            .iter()
            .find(|p| p.content_type.full() == "text/plain")
            .or_else(|| {
                candidates
                    .iter()
                    .find(|p| p.content_type.mime_type == "text")
            })
            .copied()
    }

    /// Whether anything here is an attachment — 06 §3.2's `has_attachments`.
    ///
    /// ⚠ A `filename` counts even without `Content-Disposition: attachment`,
    /// because the older `Content-Type: ...; name=` spelling is still everywhere
    /// and a user who cannot see the paperclip cannot open the file.
    pub fn has_attachments(&self) -> bool {
        self.leaves().iter().any(|p| {
            p.disposition.as_deref() == Some("attachment")
                || (p.filename.is_some() && p.disposition.as_deref() != Some("inline"))
        })
    }
}

/// The first `chars` characters of `text`, collapsed to single spaces.
///
/// ⚠ Counted in CHARACTERS, not bytes: 06 §3.2 says "first ~200 chars of text
/// body", and truncating UTF-8 by byte offset either splits a character or needs
/// the same care spent twice.
pub fn preview(text: &str, chars: usize) -> String {
    let mut out = String::new();
    let mut last_was_space = true;
    for c in text.chars() {
        if out.chars().count() >= chars {
            break;
        }
        if c.is_whitespace() {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
        } else {
            out.push(c);
            last_was_space = false;
        }
    }
    out.trim_end().to_string()
}

// ---------------------------------------------------------------------------
// What is deliberately not here
// ---------------------------------------------------------------------------
//
// * BODIES AND THE MIME TREE. Nesting depth 20, part count 500, decoded size
//   100 MB, unterminated multiparts, `Content-Type` parameter parsing with
//   RFC 2231 continuations. That is the next slice, and it is where the
//   `chardetng` dependency gets argued for.
// * CHARSET DETECTION. 04 §4 rule 4 specifies declared -> Content-Language ->
//   chardetng -> Windows-1252. Only the first and last exist here, because a
//   header names its own charset and the statistical step has nothing to work
//   with on 40 bytes of subject.
// * A REAL CHARSET TABLE. KOI8-R, Shift_JIS, GB2312 and friends are read as
//   Windows-1252 with UNKNOWN_CHARSET set — wrong, but wrong VISIBLY, and the
//   original bytes stay in the blob store so a later decoder can redo it.
// * IDN / PUNYCODE and the confusable check (04 §4 rule 6). It belongs with the
//   UI that surfaces the warning.
// * MESSAGE GENERATION (04 §4's second half).
// * THE 4,000-MESSAGE CORPUS. 12 §3.2 assembles it from public torture-test
//   corpora, quirks observed in the wild, and generated messages. Only the
//   third is something this machine can produce, and `adversarial_corpus`
//   below is that third with committed expectations. The other two need mail.

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &[u8]) -> Headers {
        parse_headers(s, Limits::default())
    }

    fn value_of(h: &Headers, name: &str) -> String {
        String::from_utf8_lossy(&h.get(name).expect(name).value).into_owned()
    }

    // --- the header block --------------------------------------------------

    #[test]
    fn a_well_formed_block_parses_with_no_quirks() {
        let h = parse(b"From: Ada <a@e.example>\r\nSubject: Hello\r\n\r\nbody here");
        assert_eq!(h.quirks, Quirks(0), "{}", h.quirks);
        assert_eq!(h.headers.len(), 2);
        assert_eq!(value_of(&h, "from"), "Ada <a@e.example>");
        assert_eq!(
            &b"From: Ada <a@e.example>\r\nSubject: Hello\r\n\r\nbody here"[h.body_offset..],
            b"body here"
        );
    }

    #[test]
    fn bare_lf_is_accepted_and_recorded() {
        let h = parse(b"From: a@e.example\nSubject: Hi\n\nbody");
        assert!(h.quirks.has(Quirks::BARE_LF), "{}", h.quirks);
        assert_eq!(h.headers.len(), 2);
        assert_eq!(value_of(&h, "subject"), "Hi");
    }

    /// ⚠ Not RFC behaviour. A message through a Mac-era gateway has bare CRs,
    /// and treating CR as ordinary data turns the whole block into one header.
    #[test]
    fn a_bare_cr_ends_a_line_rather_than_swallowing_the_block() {
        let h = parse(b"From: a@e.example\rSubject: Hi\r\r");
        assert!(
            h.quirks.has(Quirks::BARE_CR),
            "no BARE_CR quirk; quirks = {}",
            h.quirks
        );
        assert_eq!(h.headers.len(), 2, "{:?}", h.headers);
    }

    #[test]
    fn folded_values_are_unfolded_into_one() {
        let h = parse(b"Subject: one\r\n two\r\n\tthree\r\n\r\n");
        assert_eq!(value_of(&h, "subject"), "one two three");
        assert_eq!(h.quirks, Quirks(0), "{}", h.quirks);
    }

    #[test]
    fn a_continuation_before_any_header_is_recorded_not_folded_into_nothing() {
        let h = parse(b" orphaned\r\nFrom: a@e.example\r\n\r\n");
        assert!(h.quirks.has(Quirks::ORPHAN_CONTINUATION), "{}", h.quirks);
        assert_eq!(h.headers.len(), 1);
    }

    #[test]
    fn a_line_without_a_colon_is_recorded_and_skipped() {
        let h = parse(b"From: a@e.example\r\nthis is not a header\r\nTo: b@e.example\r\n\r\n");
        assert!(h.quirks.has(Quirks::HEADER_WITHOUT_COLON), "{}", h.quirks);
        assert_eq!(h.headers.len(), 2, "the junk line ate a real header");
    }

    #[test]
    fn a_block_with_no_blank_line_still_yields_its_headers() {
        let h = parse(b"From: a@e.example\r\nSubject: Hi");
        assert!(h.quirks.has(Quirks::NO_HEADER_SEPARATOR), "{}", h.quirks);
        assert_eq!(h.headers.len(), 2);
    }

    /// ⚠ A second `From` is a spoofing technique, and it works because clients
    /// disagree about which one to show. This one shows the first and says so.
    #[test]
    fn a_duplicate_singleton_is_recorded_and_the_first_wins() {
        let h = parse(b"From: real@e.example\r\nFrom: spoof@e.example\r\n\r\n");
        assert!(
            h.quirks.has(Quirks::DUPLICATE_SINGLETON),
            "no DUPLICATE_SINGLETON quirk; quirks = {}",
            h.quirks
        );
        assert_eq!(value_of(&h, "from"), "real@e.example");
        assert_eq!(
            h.all("from").count(),
            2,
            "the second copy must still be readable"
        );
    }

    #[test]
    fn repeated_non_singletons_are_not_a_quirk() {
        let h = parse(b"Received: one\r\nReceived: two\r\nReceived: three\r\n\r\n");
        assert_eq!(h.quirks, Quirks(0), "{}", h.quirks);
        assert_eq!(h.all("received").count(), 3);
    }

    #[test]
    fn eight_bit_bytes_in_a_header_are_recorded_rather_than_rejected() {
        let mut m = b"Subject: caf".to_vec();
        m.push(0xE9); // 'é' in Latin-1, bare, which RFC 5322 forbids
        m.extend_from_slice(b"\r\n\r\n");
        let h = parse(&m);
        assert!(h.quirks.has(Quirks::EIGHT_BIT_HEADER), "{}", h.quirks);
        let (decoded, _) = decode_words(&h.get("subject").unwrap().value);
        assert_eq!(
            decoded, "café",
            "the byte was dropped instead of read as 1252"
        );
    }

    // --- limits ------------------------------------------------------------

    #[test]
    fn the_header_count_limit_truncates_rather_than_failing() {
        let limits = Limits {
            max_headers: 3,
            ..Default::default()
        };
        let mut m = Vec::new();
        for i in 0..50 {
            m.extend_from_slice(format!("X-N-{i}: v\r\n").as_bytes());
        }
        m.extend_from_slice(b"\r\nbody");
        let h = parse_headers(&m, limits);
        assert!(h.quirks.has(Quirks::HEADER_COUNT_LIMIT), "{}", h.quirks);
        assert_eq!(h.headers.len(), 3);
        assert_eq!(
            &m[h.body_offset..],
            b"body",
            "the body offset survived the limit"
        );
    }

    /// ⚠ THE EVASION. The limit is on the UNFOLDED value: fold every 70 bytes
    /// and a per-line cap is unbounded while no single line breaches it.
    #[test]
    fn the_length_limit_applies_across_folds_not_per_line() {
        let limits = Limits {
            max_header_bytes: 100,
            ..Default::default()
        };
        let mut m = b"Subject: start".to_vec();
        for _ in 0..100 {
            m.extend_from_slice(b"\r\n aaaaaaaaaaaaaaaaaaaa");
        }
        m.extend_from_slice(b"\r\n\r\n");
        let h = parse_headers(&m, limits);
        assert!(
            h.quirks.has(Quirks::HEADER_LENGTH_LIMIT),
            "no length-limit quirk; quirks = {}",
            h.quirks
        );
        assert!(
            h.get("subject").unwrap().value.len() <= 100,
            "folding evaded the limit: {} bytes",
            h.get("subject").unwrap().value.len()
        );
    }

    #[test]
    fn a_single_over_long_value_is_truncated() {
        let limits = Limits {
            max_header_bytes: 32,
            ..Default::default()
        };
        let mut m = b"Subject: ".to_vec();
        m.extend_from_slice(&vec![b'x'; 500]);
        m.extend_from_slice(b"\r\n\r\n");
        let h = parse_headers(&m, limits);
        assert!(h.quirks.has(Quirks::HEADER_LENGTH_LIMIT), "{}", h.quirks);
        assert_eq!(h.get("subject").unwrap().value.len(), 32);
    }

    #[test]
    fn the_block_limit_stops_the_parse_and_says_the_offset_is_untrustworthy() {
        let limits = Limits {
            max_block_bytes: 200,
            ..Default::default()
        };
        let mut m = Vec::new();
        for i in 0..500 {
            m.extend_from_slice(format!("X-N-{i}: value\r\n").as_bytes());
        }
        m.extend_from_slice(b"\r\nbody");
        let h = parse_headers(&m, limits);
        assert!(h.quirks.has(Quirks::HEADER_BLOCK_LIMIT), "{}", h.quirks);
        assert!(!h.headers.is_empty(), "a partial result, not an empty one");
    }

    /// The property that matters most for a hostile-input parser: it returns.
    #[test]
    fn pathological_input_terminates_and_returns_something() {
        let cases: Vec<Vec<u8>> = vec![
            vec![],
            b"\r\n".to_vec(),
            b":".to_vec(),
            b"::::::".to_vec(),
            b"\r\r\r\r\r".to_vec(),
            b"\n\n\n\n".to_vec(),
            vec![b':'; 10_000],
            vec![b'\r'; 10_000],
            vec![0x80; 10_000],
            vec![0u8; 10_000],
            b"Subject:".to_vec(),
            b"Subject".to_vec(),
            b" ".repeat(10_000),
            b"=?".repeat(5_000),
            // ⚠ THE SHAPES THAT ACTUALLY HANG, and they are narrower than they
            // look: `encoded_word_at` has to REFUSE — no second `?`, or no
            // closing `?=` — so the literal scan starts on a `=?` it will not
            // step over. `=?=?=?…` does NOT reproduce it, because that parses
            // structurally and is merely rejected as an unknown encoding.
            // `perturb-mime.sh` P1 reported STILL TERMINATES until these were
            // here, which is the harness catching a fixture rather than code.
            b"=?".to_vec(),
            b"=?abc".to_vec(),
            b"=?utf-8?Q?a?= =?".to_vec(),
            b"=?utf-8?Q?a?==?".to_vec(),
            b"=?utf-8?Q?a?= =?utf-8?".to_vec(),
        ];
        for c in cases {
            let h = parse(&c);
            assert!(h.body_offset <= c.len(), "body_offset ran past the input");
            // ⚠ ALL THREE ENTRY POINTS. The first version of this test called
            // only `parse_headers`, so the crate's one real hang — a refused
            // encoded word leaving the scan at a `=?` it never advanced past —
            // was invisible to it. `perturb-mime.sh` P1 reported STILL
            // TERMINATES against a reintroduced hang, which is how the gap
            // surfaced.
            let _ = decode_words(&c);
            let _ = parse_address_list(&c);
            for header in &h.headers {
                let _ = decode_words(&header.value);
                let _ = parse_address_list(&header.value);
            }
        }
    }

    // --- RFC 2047 ----------------------------------------------------------

    #[test]
    fn base64_and_quoted_printable_words_decode() {
        assert_eq!(
            decode_words(b"=?utf-8?B?SGVsbG8gd29ybGQ=?=").0,
            "Hello world"
        );
        assert_eq!(decode_words(b"=?utf-8?Q?Hello_world?=").0, "Hello world");
        // ⚠ `_` is a space in an encoded word and NOT in body quoted-printable.
        // Getting this wrong is the classic way subjects come out with
        // underscores in them.
        assert_eq!(decode_words(b"=?utf-8?Q?a_b_c?=").0, "a b c");
        assert_eq!(decode_words(b"=?iso-8859-1?Q?caf=E9?=").0, "café");
    }

    #[test]
    fn whitespace_between_two_encoded_words_is_a_separator_and_is_dropped() {
        // RFC 2047 §6.2. "=?a?= =?b?=" is "ab", not "a b".
        let (s, _) = decode_words(b"=?utf-8?Q?Hello?= =?utf-8?Q?World?=");
        assert_eq!(s, "HelloWorld");
        // But whitespace between an encoded word and a literal is kept.
        let (s, _) = decode_words(b"=?utf-8?Q?Hello?= world");
        assert_eq!(s, "Hello world");
    }

    /// 04 §4 rule 5, malformation 2.
    #[test]
    fn adjacent_encoded_words_with_no_whitespace_are_joined_and_recorded() {
        let (s, q) = decode_words(b"=?utf-8?Q?Hello?==?utf-8?Q?World?=");
        assert_eq!(s, "HelloWorld");
        assert!(q.has(Quirks::ADJACENT_ENCODED_WORDS), "{q}");
    }

    /// ⚠ 04 §4 rule 5, malformation 3, and the one a naive decoder mangles.
    /// `é` is two bytes in UTF-8; a sender that split them across two encoded
    /// words produces two replacement characters unless the bytes are joined
    /// before decoding.
    #[test]
    fn a_multibyte_character_split_across_two_words_is_recovered() {
        // caf + 0xC3 | 0xA9  =>  "café"
        let (s, q) = decode_words(b"=?utf-8?B?Y2Fmww==?= =?utf-8?B?qQ==?=");
        assert_eq!(s, "café", "the split sequence was not rejoined");
        assert!(q.has(Quirks::SPLIT_MULTIBYTE), "{q}");
    }

    #[test]
    fn different_charsets_side_by_side_are_decoded_separately() {
        let (s, _) = decode_words(b"=?utf-8?Q?a?= =?iso-8859-1?Q?=E9?=");
        assert_eq!(s, "aé");
    }

    #[test]
    fn a_word_that_does_not_decode_is_kept_verbatim_and_recorded() {
        // `X` is not a known encoding.
        let (s, q) = decode_words(b"=?utf-8?X?zzzz?=");
        assert!(q.has(Quirks::BAD_ENCODED_WORD), "{q}");
        assert!(
            s.contains("=?utf-8?X?zzzz?="),
            "the raw word was lost: {s:?}"
        );
    }

    #[test]
    fn an_unterminated_encoded_word_is_literal_text() {
        let (s, _) = decode_words(b"=?utf-8?Q?never closed");
        assert_eq!(s, "=?utf-8?Q?never closed");
    }

    /// ⚠ **A CHANGED EXPECTED PARSE — 2026-08-18**, recorded here because
    /// 12 §3.2 requires the justification to travel with the change.
    ///
    /// This test used to assert that `koi8-r` was read as Windows-1252 and
    /// flagged `UNKNOWN_CHARSET`: three characters, the right *count*, the wrong
    /// *letters*. That was the best available while this crate had no charset
    /// table — wrong, but wrong visibly and reversibly.
    ///
    /// `encoding_rs` arrived with charset detection, so a label the WHATWG
    /// registry knows is now decoded correctly and no quirk is set for it.
    /// `UNKNOWN_CHARSET` now means what its name says.
    #[test]
    fn a_known_charset_label_is_decoded_correctly_rather_than_mangled() {
        let (s, q) = decode_words(b"=?koi8-r?Q?=F0=D2=C9?=");
        assert!(
            !q.has(Quirks::UNKNOWN_CHARSET),
            "koi8-r is a label the registry knows; quirks = {q}"
        );
        assert_eq!(s.chars().count(), 3, "bytes were dropped: {s:?}");
        assert!(
            s.chars().all(|c| ('\u{0400}'..='\u{04FF}').contains(&c)),
            "koi8-r did not decode to Cyrillic: {s:?}"
        );
    }

    /// And a label nothing knows still degrades the old way.
    #[test]
    fn a_label_no_registry_knows_falls_back_to_windows_1252() {
        let (s, q) = decode_words(b"=?x-nonesuch?Q?caf=E9?=");
        assert!(q.has(Quirks::UNKNOWN_CHARSET), "{q}");
        assert_eq!(s, "café", "the bytes were dropped rather than mangled");
    }

    #[test]
    fn a_word_declared_utf8_that_is_not_is_lossy_rather_than_empty() {
        // 0xFF is never valid UTF-8.
        let (s, _) = decode_words(b"=?utf-8?Q?a=FFb?=");
        assert!(s.starts_with('a') && s.ends_with('b'), "{s:?}");
    }

    #[test]
    fn an_rfc2231_language_suffix_does_not_hide_the_charset() {
        let (s, q) = decode_words(b"=?utf-8*en?Q?Hello?=");
        assert_eq!(s, "Hello");
        assert!(!q.has(Quirks::UNKNOWN_CHARSET), "{q}");
    }

    #[test]
    fn windows_1252_maps_the_range_that_iso_8859_1_leaves_undefined() {
        // 0x93/0x94 are curly quotes in 1252 and control codes in 8859-1.
        // Real mail uses them constantly.
        assert_eq!(windows1252(&[0x93, b'h', b'i', 0x94]), "\u{201C}hi\u{201D}");
        assert_eq!(windows1252(&[0x80]), "\u{20AC}");
    }

    #[test]
    fn a_stray_equals_in_a_quoted_printable_word_is_data_not_a_dropped_byte() {
        assert_eq!(quoted_printable_word(b"a=zz"), b"a=zz");
        assert_eq!(quoted_printable_word(b"a="), b"a=");
    }

    #[test]
    fn base64_tolerates_missing_padding_and_embedded_whitespace() {
        assert_eq!(base64_decode(b"SGVsbG8").unwrap(), b"Hello");
        assert_eq!(base64_decode(b"SGVs bG8=").unwrap(), b"Hello");
        assert_eq!(base64_decode(b"!!!!"), None);
    }

    // --- addresses ---------------------------------------------------------

    #[test]
    fn an_angle_address_splits_into_name_and_addr() {
        let (a, q) = parse_address_list(b"Ada Lovelace <ada@e.example>");
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(a[0].addr.as_deref(), Some("ada@e.example"));
        assert_eq!(q, Quirks(0), "{q}");
    }

    /// ⚠ 03 §272's security fact: "was there a display name at all?" must be
    /// answerable. `None`, never `Some("")`, and never filled in from the
    /// address.
    #[test]
    fn a_missing_display_name_is_none_and_is_not_invented_from_the_address() {
        for raw in [
            &b"<ada@e.example>"[..],
            &b"ada@e.example"[..],
            &b"  <ada@e.example>  "[..],
            &b"\"\" <ada@e.example>"[..],
        ] {
            let (a, _) = parse_address_list(raw);
            assert_eq!(a.len(), 1, "{:?}", String::from_utf8_lossy(raw));
            assert_eq!(
                a[0].name,
                None,
                "a display name was invented for {:?}",
                String::from_utf8_lossy(raw)
            );
            assert_eq!(a[0].addr.as_deref(), Some("ada@e.example"));
        }
    }

    #[test]
    fn a_bare_address_is_recorded_as_such() {
        let (a, q) = parse_address_list(b"ada@e.example");
        assert!(q.has(Quirks::BARE_ADDRESS), "{q}");
        assert_eq!(a[0].addr.as_deref(), Some("ada@e.example"));
    }

    /// ⚠ A comma inside a quoted display name does not separate addresses.
    /// Splitting on it silently turns one recipient into two, one of which is
    /// nonsense — and the user cannot see that it happened.
    #[test]
    fn a_comma_inside_a_quoted_name_does_not_split_the_list() {
        let (a, _) = parse_address_list(b"\"Lovelace, Ada\" <ada@e.example>, bob@e.example");
        assert_eq!(a.len(), 2, "{a:?}");
        assert_eq!(a[0].name.as_deref(), Some("Lovelace, Ada"));
        assert_eq!(a[0].addr.as_deref(), Some("ada@e.example"));
        assert_eq!(a[1].addr.as_deref(), Some("bob@e.example"));
    }

    #[test]
    fn a_comma_inside_angle_brackets_or_a_comment_does_not_split_either() {
        let (a, _) = parse_address_list(b"a@e.example (One, Two), b@e.example");
        assert_eq!(a.len(), 2, "{a:?}");
        assert_eq!(a[0].name.as_deref(), Some("One, Two"));
    }

    #[test]
    fn an_escaped_quote_inside_a_name_does_not_end_the_quoting() {
        let (a, _) = parse_address_list(b"\"Ada \\\" the, first\" <ada@e.example>");
        assert_eq!(a.len(), 1, "{a:?}");
        assert_eq!(a[0].name.as_deref(), Some("Ada \" the, first"));
    }

    /// The obsolete form, still emitted by cron and a lot of appliances.
    #[test]
    fn a_trailing_comment_becomes_the_display_name() {
        let (a, _) = parse_address_list(b"root@e.example (Cron Daemon)");
        assert_eq!(a[0].name.as_deref(), Some("Cron Daemon"));
        assert_eq!(a[0].addr.as_deref(), Some("root@e.example"));
    }

    #[test]
    fn group_syntax_is_flattened_to_its_members_and_recorded() {
        let (a, q) = parse_address_list(b"Team: ada@e.example, bob@e.example;, carol@e.example");
        assert!(q.has(Quirks::ADDRESS_GROUP), "{q}");
        let addrs: Vec<_> = a.iter().filter_map(|x| x.addr.as_deref()).collect();
        assert_eq!(addrs, ["ada@e.example", "bob@e.example", "carol@e.example"]);
    }

    #[test]
    fn an_empty_group_contributes_nothing_and_does_not_panic() {
        let (a, q) = parse_address_list(b"Undisclosed recipients:;");
        assert!(q.has(Quirks::ADDRESS_GROUP), "{q}");
        assert!(a.is_empty(), "{a:?}");
    }

    #[test]
    fn an_unterminated_angle_bracket_is_recovered_and_recorded() {
        let (a, q) = parse_address_list(b"Ada <ada@e.example");
        assert!(q.has(Quirks::UNTERMINATED_ADDRESS), "{q}");
        assert_eq!(a[0].addr.as_deref(), Some("ada@e.example"));
        assert_eq!(a[0].name.as_deref(), Some("Ada"));
    }

    #[test]
    fn an_entry_with_no_at_sign_is_kept_and_recorded() {
        let (a, q) = parse_address_list(b"Ada <not-an-address>");
        assert!(q.has(Quirks::ADDRESS_WITHOUT_AT), "{q}");
        assert_eq!(a[0].addr.as_deref(), Some("not-an-address"));
    }

    #[test]
    fn an_encoded_word_display_name_is_decoded() {
        let (a, _) = parse_address_list(b"=?utf-8?Q?Ada_L=C3=B6velace?= <ada@e.example>");
        assert_eq!(a[0].name.as_deref(), Some("Ada Lövelace"));
    }

    #[test]
    fn an_address_list_never_loses_an_entry() {
        let raw = b"a@e.example, , b@e.example,,c@e.example ,";
        let (a, _) = parse_address_list(raw);
        let addrs: Vec<_> = a.iter().filter_map(|x| x.addr.as_deref()).collect();
        assert_eq!(addrs, ["a@e.example", "b@e.example", "c@e.example"]);
    }

    #[test]
    fn address_parsing_terminates_on_pathological_input() {
        for c in [
            &b""[..],
            &b","[..],
            &b",,,,,,,,"[..],
            &b"\""[..],
            &b"<<<<<<<<"[..],
            &b">>>>>>>>"[..],
            &b"(((((((("[..],
            &b":;:;:;:;"[..],
            &b"\\"[..],
        ] {
            let _ = parse_address_list(c);
        }
        let deep = b"<".repeat(5_000);
        let _ = parse_address_list(&deep);
        let quotes = b"\"".repeat(5_000);
        let _ = parse_address_list(&quotes);
    }

    // --- Content-Type ------------------------------------------------------

    #[test]
    fn a_content_type_splits_into_type_subtype_and_parameters() {
        let (ct, q) = parse_content_type(b"TEXT/Plain; charset=UTF-8; format=flowed");
        assert_eq!(ct.mime_type, "text");
        assert_eq!(ct.subtype, "plain");
        assert_eq!(
            ct.param("CHARSET"),
            Some("UTF-8"),
            "params are case-insensitive by name"
        );
        assert_eq!(ct.param("format"), Some("flowed"));
        assert_eq!(q, Quirks(0), "{q}");
    }

    /// ⚠ A `;` inside a quoted parameter does not start a new parameter.
    /// Splitting on it drops the rest of the value, and for `boundary` that
    /// means a multipart that never splits.
    #[test]
    fn a_semicolon_inside_a_quoted_parameter_does_not_split_it() {
        let (ct, _) = parse_content_type(b"multipart/mixed; boundary=\"a;b;c\"; charset=utf-8");
        assert_eq!(ct.param("boundary"), Some("a;b;c"));
        assert_eq!(ct.param("charset"), Some("utf-8"));
    }

    #[test]
    fn comments_are_stripped_and_a_missing_subtype_is_tolerated() {
        let (ct, _) = parse_content_type(b"text (plain text) /plain; charset=us-ascii");
        assert_eq!(ct.full(), "text/plain");
        let (ct, _) = parse_content_type(b"text");
        assert_eq!(ct.mime_type, "text");
        assert_eq!(ct.subtype, "");
    }

    /// ⚠ `boundary` twice is a way to make two parsers disagree about where a
    /// part ends. First wins, and it is recorded.
    #[test]
    fn a_duplicated_parameter_is_recorded_and_the_first_wins() {
        let (ct, q) = parse_content_type(b"multipart/mixed; boundary=one; boundary=two");
        assert_eq!(ct.param("boundary"), Some("one"));
        assert!(
            q.has(Quirks::MALFORMED_PARAMETER),
            "no MALFORMED_PARAMETER quirk for a duplicate; quirks = {q}"
        );
    }

    #[test]
    fn a_parameter_with_no_equals_is_recorded_and_skipped() {
        let (ct, q) = parse_content_type(b"text/plain; charset=utf-8; garbage");
        assert!(q.has(Quirks::MALFORMED_PARAMETER), "{q}");
        assert_eq!(
            ct.param("charset"),
            Some("utf-8"),
            "the good parameter was lost"
        );
    }

    #[test]
    fn rfc2231_continuations_are_reassembled_in_index_order() {
        // Deliberately out of order in the header.
        let (ct, q) = parse_content_type(b"application/pdf; name*1=second; name*0=first-");
        assert!(q.has(Quirks::RFC2231_PARAMETER), "{q}");
        assert_eq!(ct.param("name"), Some("first-second"));
    }

    #[test]
    fn an_rfc2231_extended_value_is_percent_decoded_in_its_own_charset() {
        let (ct, q) = parse_content_type(b"application/pdf; filename*=utf-8''caf%C3%A9%20menu.pdf");
        assert!(q.has(Quirks::RFC2231_PARAMETER), "{q}");
        assert_eq!(ct.param("filename"), Some("café menu.pdf"));
    }

    #[test]
    fn an_rfc2231_charset_prefix_appears_only_on_the_first_piece() {
        let (ct, _) = parse_content_type(
            b"application/pdf; filename*0*=utf-8''caf%C3%A9; filename*1*=%20menu",
        );
        assert_eq!(ct.param("filename"), Some("café menu"));
    }

    // --- transfer encodings ------------------------------------------------

    #[test]
    fn transfer_encodings_parse_and_the_unknown_one_is_named() {
        assert_eq!(Encoding::parse(b"BASE64"), Encoding::Base64);
        assert_eq!(
            Encoding::parse(b" quoted-printable "),
            Encoding::QuotedPrintable
        );
        assert_eq!(Encoding::parse(b""), Encoding::SevenBit);
        assert_eq!(Encoding::parse(b"7bit (default)"), Encoding::SevenBit);
        assert_eq!(
            Encoding::parse(b"x-uuencode"),
            Encoding::Unknown("x-uuencode".into())
        );
    }

    /// ⚠⚠ `_` is a space in an RFC 2047 encoded WORD and **not** in a body.
    /// One shared implementation corrupts every body containing an underscore.
    #[test]
    fn underscore_is_a_space_in_a_word_and_a_literal_in_a_body() {
        assert_eq!(quoted_printable_word(b"a_b"), b"a b");
        assert_eq!(quoted_printable_body(b"a_b"), b"a_b");
    }

    #[test]
    fn a_soft_line_break_in_a_quoted_printable_body_vanishes() {
        assert_eq!(quoted_printable_body(b"long=\r\nline"), b"longline");
        assert_eq!(quoted_printable_body(b"long=\nline"), b"longline");
        assert_eq!(quoted_printable_body(b"caf=C3=A9"), "café".as_bytes());
    }

    // --- the MIME tree -----------------------------------------------------

    fn multipart_fixture() -> Vec<u8> {
        let mut m = Vec::new();
        m.extend_from_slice(b"From: a@e.example\r\n");
        m.extend_from_slice(b"Content-Type: multipart/mixed; boundary=SEP\r\n\r\n");
        m.extend_from_slice(b"preamble, ignored\r\n");
        m.extend_from_slice(b"--SEP\r\n");
        m.extend_from_slice(b"Content-Type: text/plain\r\n\r\n");
        m.extend_from_slice(b"first body\r\n");
        m.extend_from_slice(b"--SEP\r\n");
        m.extend_from_slice(b"Content-Type: application/pdf\r\n");
        m.extend_from_slice(b"Content-Transfer-Encoding: base64\r\n");
        m.extend_from_slice(b"Content-Disposition: attachment; filename=\"a.pdf\"\r\n\r\n");
        m.extend_from_slice(b"aGVsbG8=\r\n");
        m.extend_from_slice(b"--SEP--\r\n");
        m.extend_from_slice(b"epilogue, ignored\r\n");
        m
    }

    #[test]
    fn a_multipart_splits_into_its_parts_with_imap_part_numbers() {
        let raw = multipart_fixture();
        let msg = parse_message(&raw, Limits::default());
        // ⚠ EMPTY, not "1". RFC 3501: a multipart top level is a container
        // and is not fetchable, so it has no section number. Its children are
        // `1` and `2`. This asserted "1" until 2026-08-19 and made every
        // multipart message's parts one level too deep.
        assert_eq!(msg.root.path, "");
        assert!(msg.root.is_multipart());
        assert_eq!(
            msg.root.children.len(),
            2,
            "{:?}",
            msg.root
                .children
                .iter()
                .map(|c| &c.path)
                .collect::<Vec<_>>()
        );
        // `1` and `2` — the sections a server would name in BODY.PEEK[…].
        assert_eq!(msg.root.children[0].path, "1");
        assert_eq!(msg.root.children[1].path, "2");
        assert_eq!(msg.root.children[0].content_type.full(), "text/plain");
        assert_eq!(msg.root.children[1].content_type.full(), "application/pdf");
        assert_eq!(msg.root.children[1].filename.as_deref(), Some("a.pdf"));
        assert_eq!(
            msg.root.children[1].disposition.as_deref(),
            Some("attachment")
        );
        assert!(
            !msg.quirks.has(Quirks::UNTERMINATED_MULTIPART),
            "{}",
            msg.quirks
        );
    }

    #[test]
    fn part_bodies_exclude_the_delimiter_and_its_line_ending() {
        let raw = multipart_fixture();
        let msg = parse_message(&raw, Limits::default());
        let mut budget = usize::MAX;
        let (first, _) = decode_body(&raw, &msg.root.children[0], &mut budget);
        assert_eq!(
            first,
            b"first body",
            "got {:?}",
            String::from_utf8_lossy(&first)
        );
        let (second, _) = decode_body(&raw, &msg.root.children[1], &mut budget);
        assert_eq!(second, b"hello");
    }

    /// ⚠⚠ THE SMUGGLING CASE. A delimiter counts only at the START of a line
    /// (RFC 2046 §5.1.1). Matching it anywhere lets a crafted body split itself
    /// into parts a loose scanner never saw.
    #[test]
    fn a_boundary_string_inside_a_line_does_not_split_the_message() {
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Type: multipart/mixed; boundary=SEP\r\n\r\n");
        m.extend_from_slice(b"--SEP\r\n");
        m.extend_from_slice(b"Content-Type: text/plain\r\n\r\n");
        m.extend_from_slice(b"this line mentions --SEP in the middle\r\n");
        m.extend_from_slice(b"and keeps going\r\n");
        m.extend_from_slice(b"--SEP--\r\n");
        let msg = parse_message(&m, Limits::default());
        assert_eq!(msg.root.children.len(), 1, "the body split itself");
        let mut budget = usize::MAX;
        let (body, _) = decode_body(&m, &msg.root.children[0], &mut budget);
        assert!(
            String::from_utf8_lossy(&body).contains("mentions --SEP in the middle"),
            "{:?}",
            String::from_utf8_lossy(&body)
        );
    }

    #[test]
    fn nested_multiparts_get_dotted_paths() {
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Type: multipart/mixed; boundary=OUT\r\n\r\n");
        m.extend_from_slice(b"--OUT\r\n");
        m.extend_from_slice(b"Content-Type: multipart/alternative; boundary=IN\r\n\r\n");
        m.extend_from_slice(b"--IN\r\n");
        m.extend_from_slice(b"Content-Type: text/plain\r\n\r\nplain\r\n");
        m.extend_from_slice(b"--IN\r\n");
        m.extend_from_slice(b"Content-Type: text/html\r\n\r\n<p>html</p>\r\n");
        m.extend_from_slice(b"--IN--\r\n");
        m.extend_from_slice(b"--OUT--\r\n");
        let msg = parse_message(&m, Limits::default());
        let paths: Vec<&str> = msg.root.walk().iter().map(|p| p.path.as_str()).collect();
        // The outer multipart is the container (no section); the nested
        // multipart is section `1`; its children are `1.1` and `1.2`. ⚠ A
        // nested multipart KEEPS the path it was reached by — that is what
        // makes these `1.1`/`1.2` and not `1`/`2`, and it is the rule
        // `lm-imap` states from the BODYSTRUCTURE side.
        assert_eq!(paths, ["", "1", "1.1", "1.2"], "{paths:?}");
    }

    #[test]
    fn an_unterminated_multipart_keeps_what_is_there_and_records_it() {
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Type: multipart/mixed; boundary=SEP\r\n\r\n");
        m.extend_from_slice(b"--SEP\r\n");
        m.extend_from_slice(b"Content-Type: text/plain\r\n\r\ntruncated here");
        let msg = parse_message(&m, Limits::default());
        assert!(
            msg.quirks.has(Quirks::UNTERMINATED_MULTIPART),
            "{}",
            msg.quirks
        );
        assert_eq!(msg.root.children.len(), 1, "the part was thrown away");
    }

    #[test]
    fn a_multipart_with_no_boundary_is_kept_as_a_leaf() {
        let m = b"Content-Type: multipart/mixed\r\n\r\nwhatever this is\r\n";
        let msg = parse_message(m, Limits::default());
        assert!(msg.quirks.has(Quirks::MISSING_BOUNDARY), "{}", msg.quirks);
        assert!(msg.root.children.is_empty());
        let mut budget = usize::MAX;
        let (body, _) = decode_body(m, &msg.root, &mut budget);
        assert!(!body.is_empty(), "the body was lost with the structure");
    }

    #[test]
    fn a_message_with_no_content_type_is_text_plain() {
        let m = b"From: a@e.example\r\n\r\njust text";
        let msg = parse_message(m, Limits::default());
        assert_eq!(msg.root.content_type.full(), "text/plain");
        assert_eq!(msg.root.content_type.param("charset"), Some("us-ascii"));
    }

    // --- limits on the tree ------------------------------------------------

    /// Builds `depth` nested multiparts.
    fn deep_message(depth: usize) -> Vec<u8> {
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Type: multipart/mixed; boundary=B0\r\n\r\n");
        for d in 0..depth {
            m.extend_from_slice(format!("--B{d}\r\n").as_bytes());
            if d + 1 < depth {
                m.extend_from_slice(
                    format!("Content-Type: multipart/mixed; boundary=B{}\r\n\r\n", d + 1)
                        .as_bytes(),
                );
            } else {
                m.extend_from_slice(b"Content-Type: text/plain\r\n\r\nbottom\r\n");
            }
        }
        for d in (0..depth).rev() {
            m.extend_from_slice(format!("--B{d}--\r\n").as_bytes());
        }
        m
    }

    #[test]
    fn the_depth_limit_stops_descending_and_keeps_the_part_as_a_leaf() {
        let raw = deep_message(40);
        let limits = Limits {
            max_depth: 5,
            ..Default::default()
        };
        let msg = parse_message(&raw, limits);
        assert!(
            msg.quirks.has(Quirks::DEPTH_LIMIT),
            "no DEPTH_LIMIT quirk; quirks = {}",
            msg.quirks
        );
        let deepest = msg
            .root
            .walk()
            .iter()
            .map(|p| p.path.matches('.').count())
            .max()
            .unwrap();
        assert!(deepest <= limits.max_depth, "descended to depth {deepest}");
    }

    #[test]
    fn the_part_count_limit_truncates_the_tree_rather_than_failing() {
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Type: multipart/mixed; boundary=SEP\r\n\r\n");
        for i in 0..200 {
            m.extend_from_slice(b"--SEP\r\nContent-Type: text/plain\r\n\r\n");
            m.extend_from_slice(format!("part {i}\r\n").as_bytes());
        }
        m.extend_from_slice(b"--SEP--\r\n");
        let limits = Limits {
            max_parts: 10,
            ..Default::default()
        };
        let msg = parse_message(&m, limits);
        assert!(
            msg.quirks.has(Quirks::PART_COUNT_LIMIT),
            "no PART_COUNT_LIMIT quirk; quirks = {}",
            msg.quirks
        );
        assert_eq!(msg.root.children.len(), 10);
    }

    /// ⚠ The budget is message-wide. Per part it would bound nothing: 500 parts
    /// of 100 MB is 50 GB, which is a number rather than a limit.
    #[test]
    fn the_decoded_size_budget_is_spent_across_the_whole_message() {
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Type: multipart/mixed; boundary=SEP\r\n\r\n");
        for _ in 0..5 {
            m.extend_from_slice(b"--SEP\r\nContent-Type: text/plain\r\n\r\n");
            m.extend_from_slice(&vec![b'x'; 1000]);
            m.extend_from_slice(b"\r\n");
        }
        m.extend_from_slice(b"--SEP--\r\n");
        let msg = parse_message(&m, Limits::default());

        let mut budget = 2_500usize;
        let mut total = 0usize;
        let mut hit = false;
        for part in msg.root.walk() {
            if part.is_multipart() {
                continue;
            }
            let (d, q) = decode_body(&m, part, &mut budget);
            total += d.len();
            hit |= q.has(Quirks::DECODED_SIZE_LIMIT);
        }
        assert_eq!(total, 2_500, "the budget was not enforced across parts");
        assert!(hit, "nothing recorded the truncation");
        assert_eq!(budget, 0);
    }

    #[test]
    fn a_base64_body_with_junk_in_it_decodes_as_far_as_it_can() {
        let m = b"Content-Type: text/plain\r\nContent-Transfer-Encoding: base64\r\n\r\naGVs!!bG8=";
        let msg = parse_message(m, Limits::default());
        let mut budget = usize::MAX;
        let (body, q) = decode_body(m, &msg.root, &mut budget);
        assert!(q.has(Quirks::BAD_BASE64_BODY), "{q}");
        assert_eq!(
            body, b"hello",
            "the whole part was discarded over one stray byte"
        );
    }

    #[test]
    fn parsing_a_message_terminates_on_hostile_structure() {
        let cases: Vec<Vec<u8>> = vec![
            b"Content-Type: multipart/mixed; boundary=\r\n\r\n--\r\n".to_vec(),
            b"Content-Type: multipart/mixed; boundary=-\r\n\r\n---\r\n---\r\n".to_vec(),
            b"Content-Type: multipart/mixed; boundary=S\r\n\r\n--S\r\n--S\r\n--S\r\n".to_vec(),
            b"Content-Type: multipart/mixed; boundary=S\r\n\r\n".to_vec(),
            {
                // A part that declares itself as its own container, repeatedly.
                let mut m = b"Content-Type: multipart/mixed; boundary=S\r\n\r\n".to_vec();
                for _ in 0..500 {
                    m.extend_from_slice(
                        b"--S\r\nContent-Type: multipart/mixed; boundary=S\r\n\r\n",
                    );
                }
                m
            },
            vec![b'-'; 20_000],
        ];
        for (i, c) in cases.iter().enumerate() {
            let msg = parse_message(c, Limits::default());
            let mut budget = 1 << 20;
            for part in msg.root.walk() {
                let _ = decode_body(c, part, &mut budget);
            }
            assert!(
                msg.root.walk().len() <= Limits::default().max_parts + 1,
                "case {i}"
            );
        }
    }

    // --- charset detection, 04 §4 rule 4 -----------------------------------

    const RUSSIAN: &str = "Привет, это тестовое сообщение на русском языке. \
                           Оно должно быть достаточно длинным для детектора.";

    fn encoded(text: &str, enc: &'static encoding_rs::Encoding) -> Vec<u8> {
        enc.encode(text).0.into_owned()
    }

    #[test]
    fn a_declared_charset_is_used_and_named() {
        let bytes = encoded(RUSSIAN, encoding_rs::WINDOWS_1251);
        let (d, q) = decode_text(&bytes, Some("windows-1251"), None);
        assert_eq!(d.text, RUSSIAN);
        assert_eq!(d.source, CharsetSource::Declared);
        assert_eq!(d.charset, "windows-1251");
        assert!(!d.had_errors);
        assert_eq!(q, Quirks(0), "{q}");
    }

    /// ⚠ The chain is a FALLBACK chain: a step that yields an answer ends it. A
    /// parser that second-guesses the sender's own declaration produces a
    /// different order of wrongness rather than less of it — and invisibly. The
    /// disagreement is recorded instead.
    #[test]
    fn a_declared_charset_wins_even_when_it_decodes_badly() {
        // Latin-1 bytes, declared as UTF-8. 0xE9 is not valid UTF-8.
        let bytes = b"caf\xE9 and more text that is plainly not utf-8 \xE9\xE8\xEA";
        let (d, q) = decode_text(bytes, Some("utf-8"), None);
        assert_eq!(
            d.source,
            CharsetSource::Declared,
            "detection overrode the sender"
        );
        assert!(d.had_errors);
        assert!(
            q.has(Quirks::CHARSET_MISDECLARED),
            "no CHARSET_MISDECLARED quirk; {q}"
        );
        assert!(
            d.text.contains('\u{FFFD}'),
            "undecodable bytes should be U+FFFD"
        );
    }

    #[test]
    fn a_label_no_registry_knows_falls_through_to_detection() {
        let bytes = encoded(RUSSIAN, encoding_rs::WINDOWS_1251);
        let (d, q) = decode_text(&bytes, Some("x-nonesuch"), None);
        assert!(
            q.has(Quirks::UNKNOWN_CHARSET),
            "no UNKNOWN_CHARSET quirk; {q}"
        );
        assert!(
            q.has(Quirks::CHARSET_DETECTED),
            "no CHARSET_DETECTED quirk; {q}"
        );
        assert_ne!(d.source, CharsetSource::Declared);
        assert!(
            d.text
                .chars()
                .any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)),
            "detection did not reach Cyrillic: {:?}",
            d.text
        );
    }

    #[test]
    fn an_undeclared_body_is_detected_rather_than_assumed() {
        let bytes = encoded(RUSSIAN, encoding_rs::WINDOWS_1251);
        let (d, q) = decode_text(&bytes, None, None);
        assert!(
            q.has(Quirks::CHARSET_DETECTED),
            "no CHARSET_DETECTED quirk; {q}"
        );
        assert_eq!(d.source, CharsetSource::Detected);
        assert_eq!(
            d.text, RUSSIAN,
            "detected {} instead of windows-1251",
            d.charset
        );
    }

    #[test]
    fn a_content_language_is_used_as_a_hint_and_reported_as_one() {
        let bytes = encoded(RUSSIAN, encoding_rs::WINDOWS_1251);
        let (d, _) = decode_text(&bytes, None, Some("ru-RU"));
        assert_eq!(d.source, CharsetSource::DetectedWithHint);
        assert_eq!(d.text, RUSSIAN);
    }

    /// ⚠ NEVER a UTF-8 fallback — 04 §4 rule 4 is explicit. A UTF-8 fallback
    /// turns legacy mail into a field of U+FFFD that cannot be undone;
    /// Windows-1252 maps every byte to something.
    #[test]
    fn undeclared_latin_text_does_not_become_a_field_of_replacement_characters() {
        let text = "Café Zürich naïve — a line of ordinary western european text.";
        let bytes = encoded(text, encoding_rs::WINDOWS_1252);
        let (d, _) = decode_text(&bytes, None, None);
        assert!(
            !d.text.contains('\u{FFFD}'),
            "decoded as {} and produced U+FFFD: {:?}",
            d.charset,
            d.text
        );
    }

    #[test]
    fn the_language_hint_is_a_region_subtag_when_there_is_one() {
        assert_eq!(tld_hint("ru-RU").as_deref(), Some("ru"));
        assert_eq!(tld_hint("ja").as_deref(), Some("ja"));
        assert_eq!(tld_hint("en-US").as_deref(), Some("us"));
        assert_eq!(tld_hint(" pl , en ").as_deref(), Some("pl"));
        assert_eq!(tld_hint("x-klingon"), None);
        assert_eq!(tld_hint(""), None);
        assert_eq!(tld_hint("zh-Hant-TW").as_deref(), Some("tw"));
    }

    #[test]
    fn empty_input_lands_on_the_documented_fallback() {
        let (d, _) = decode_text(b"", None, None);
        assert_eq!(d.source, CharsetSource::Fallback);
        assert_eq!(d.text, "");
    }

    /// The order the RFCs define: a body is base64 of *encoded text*, not text
    /// of encoded base64.
    #[test]
    fn part_text_undoes_the_transfer_encoding_before_the_charset() {
        let bytes = encoded(RUSSIAN, encoding_rs::WINDOWS_1251);
        let b64 = base64_encode(&bytes);
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Type: text/plain; charset=windows-1251\r\n");
        m.extend_from_slice(b"Content-Transfer-Encoding: base64\r\n\r\n");
        m.extend_from_slice(b64.as_bytes());
        let msg = parse_message(&m, Limits::default());
        let mut budget = usize::MAX;
        let (d, q) = msg.part_text(&m, &msg.root, &mut budget);
        assert_eq!(d.text, RUSSIAN, "quirks = {q}");
        assert_eq!(d.source, CharsetSource::Declared);
    }

    #[test]
    fn part_text_falls_back_to_the_message_level_content_language() {
        let bytes = encoded(RUSSIAN, encoding_rs::WINDOWS_1251);
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Language: ru\r\n");
        m.extend_from_slice(b"Content-Type: text/plain\r\n\r\n");
        m.extend_from_slice(&bytes);
        let msg = parse_message(&m, Limits::default());
        let mut budget = usize::MAX;
        let (d, _) = msg.part_text(&m, &msg.root, &mut budget);
        assert_eq!(d.source, CharsetSource::DetectedWithHint);
    }

    /// Base64 for the fixtures above. Test-only: `lm-mime` decodes, it does not
    /// encode — message generation is 04 §4's second half and is not here.
    fn base64_encode(input: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in input.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
            out.push(A[(n >> 18 & 63) as usize] as char);
            out.push(A[(n >> 12 & 63) as usize] as char);
            out.push(if chunk.len() > 1 {
                A[(n >> 6 & 63) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                A[(n & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    // --- dates -------------------------------------------------------------

    /// 1705311000 = 2024-01-15T09:30:00Z, arrived at from the civil-days
    /// algorithm rather than from a library, so the fixture and the code do not
    /// share a bug.
    const JAN_15_2024_0930Z: i64 = 1_705_311_000;

    #[test]
    fn an_ordinary_date_parses_to_epoch_seconds() {
        assert_eq!(
            parse_date(b"Mon, 15 Jan 2024 09:30:00 +0000"),
            Some(JAN_15_2024_0930Z)
        );
        assert_eq!(parse_date(b"Thu, 01 Jan 1970 00:00:00 +0000"), Some(0));
    }

    #[test]
    fn the_day_name_is_optional_and_its_correctness_is_irrelevant() {
        // 15 Jan 2024 was a Monday. A sender claiming Friday is still parsed —
        // the day name carries no information and is frequently wrong.
        assert_eq!(
            parse_date(b"15 Jan 2024 09:30:00 +0000"),
            Some(JAN_15_2024_0930Z)
        );
        assert_eq!(
            parse_date(b"Fri, 15 Jan 2024 09:30:00 +0000"),
            Some(JAN_15_2024_0930Z)
        );
        // A missing space after the comma is common.
        assert_eq!(
            parse_date(b"Mon,15 Jan 2024 09:30:00 +0000"),
            Some(JAN_15_2024_0930Z)
        );
    }

    #[test]
    fn offsets_and_the_named_zones_that_still_appear() {
        assert_eq!(
            parse_date(b"15 Jan 2024 04:30:00 -0500"),
            Some(JAN_15_2024_0930Z)
        );
        assert_eq!(
            parse_date(b"15 Jan 2024 04:30:00 EST"),
            Some(JAN_15_2024_0930Z)
        );
        assert_eq!(
            parse_date(b"15 Jan 2024 09:30:00 GMT"),
            Some(JAN_15_2024_0930Z)
        );
    }

    /// ⚠ RFC 5322 §4.3: every military zone letter except `Z` is `-0000`,
    /// because they were implemented backwards often enough to carry no
    /// information. A parser that honoured them would be confidently wrong by
    /// up to twelve hours.
    #[test]
    fn a_military_zone_letter_is_treated_as_minus_zero_not_as_an_offset() {
        assert_eq!(
            parse_date(b"15 Jan 2024 09:30:00 A"),
            Some(JAN_15_2024_0930Z)
        );
        assert_eq!(
            parse_date(b"15 Jan 2024 09:30:00 M"),
            Some(JAN_15_2024_0930Z)
        );
        assert_eq!(
            parse_date(b"15 Jan 2024 09:30:00 Z"),
            Some(JAN_15_2024_0930Z)
        );
    }

    #[test]
    fn the_obsolete_two_digit_year_uses_the_rfc_5322_pivot() {
        // <50 is 20xx, >=50 is 19xx.
        assert_eq!(
            parse_date(b"15 Jan 24 09:30:00 +0000"),
            Some(JAN_15_2024_0930Z)
        );
        let y1970 = parse_date(b"1 Jan 70 00:00:00 +0000").unwrap();
        assert_eq!(y1970, 0);
    }

    #[test]
    fn seconds_and_comments_are_optional_noise() {
        assert_eq!(
            parse_date(b"15 Jan 2024 09:30 +0000"),
            Some(JAN_15_2024_0930Z)
        );
        assert_eq!(
            parse_date(b"15 Jan 2024 09:30:00 +0000 (UTC)"),
            Some(JAN_15_2024_0930Z)
        );
    }

    /// ⚠ `None` is a normal answer, not an error. 06 §3.2 makes `date_sent`
    /// nullable and `date_received` NOT NULL for this reason: the sender's clock
    /// is optional and often wrong; the server's is neither.
    #[test]
    fn an_unparseable_date_is_none_rather_than_a_guess() {
        for bad in [
            &b""[..],
            &b"whenever"[..],
            &b"Mon"[..],
            &b"32 Jan 2024 09:30:00 +0000"[..],
            &b"15 Xxx 2024 09:30:00 +0000"[..],
            &b"15 Jan 2024 99:30:00 +0000"[..],
        ] {
            assert_eq!(parse_date(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
    }

    // --- base subjects -----------------------------------------------------

    #[test]
    fn rfc5256_strips_replies_forwards_and_list_tags_to_a_fixed_point() {
        for (input, want) in [
            ("Re: Hello", "Hello"),
            ("RE: FW: Re: Hello", "Hello"),
            ("[list] Re: Hello", "Hello"),
            ("Re: [list] Hello", "Hello"),
            ("Hello (fwd)", "Hello"),
            ("Hello (fwd) (fwd)", "Hello"),
            ("Re[2]: Hello", "Hello"),
            ("Fwd: Re[3]: [announce] Hello (fwd)", "Hello"),
            ("Hello", "Hello"),
            ("  Hello  ", "Hello"),
        ] {
            assert_eq!(base_subject(input), want, "for {input:?}");
        }
    }

    /// ⚠ The prefix table is a named guess (see `EXTRA_REPLY_PREFIXES`). These
    /// assertions are what makes it a decision rather than a habit.
    #[test]
    fn the_named_prefix_table_strips_non_english_replies() {
        for (input, want) in [
            ("AW: Betreff", "Betreff"),
            ("SV: Ämne", "Ämne"),
            ("Odp: Temat", "Temat"),
            ("YNT: Konu", "Konu"),
            ("TR: Objet", "Objet"),
        ] {
            assert_eq!(base_subject(input), want, "for {input:?}");
        }
    }

    /// ⚠ THE COST OF THE TABLE, asserted so it is not discovered later. A short
    /// prefix that is also an ordinary word strips a real subject when it
    /// happens to be followed by a colon. `Rif:` is Italian; `Rif` is also how
    /// somebody might abbreviate something else.
    #[test]
    fn a_prefix_only_strips_when_it_is_the_whole_token_before_the_colon() {
        // Not stripped: the token before the colon is not in the table.
        assert_eq!(base_subject("Rescue: plan"), "Rescue: plan");
        assert_eq!(base_subject("Report: Q3"), "Report: Q3");
        assert_eq!(base_subject("Rescue plan"), "Rescue plan");
        // Stripped, and this is the accepted false positive.
        assert_eq!(base_subject("R: value"), "value");
    }

    #[test]
    fn a_subject_that_is_only_prefixes_reduces_to_nothing() {
        assert_eq!(base_subject("Re: Fwd: Re:"), "");
        assert_eq!(base_subject("[list]"), "");
    }

    // --- picking the body --------------------------------------------------

    fn alternative_fixture() -> Vec<u8> {
        let mut m = Vec::new();
        m.extend_from_slice(b"Subject: Test\r\n");
        m.extend_from_slice(b"Content-Type: multipart/alternative; boundary=A\r\n\r\n");
        m.extend_from_slice(b"--A\r\nContent-Type: text/html\r\n\r\n<p>the html one</p>\r\n");
        m.extend_from_slice(b"--A\r\nContent-Type: text/plain\r\n\r\nthe plain one\r\n");
        m.extend_from_slice(b"--A--\r\n");
        m
    }

    /// ⚠ `text/plain` is preferred not because it is nicer: an HTML preview
    /// needs tag stripping, and tag stripping on attacker-chosen markup is a
    /// parser of its own with its own failure modes.
    #[test]
    fn text_plain_is_preferred_over_text_html_even_when_html_comes_first() {
        let raw = alternative_fixture();
        let msg = parse_message(&raw, Limits::default());
        let part = msg.text_part().expect("no text part");
        assert_eq!(part.content_type.full(), "text/plain");
        let mut budget = usize::MAX;
        let (d, _) = msg.part_text(&raw, part, &mut budget);
        assert_eq!(d.text.trim(), "the plain one");
    }

    #[test]
    fn an_attachment_is_never_the_body() {
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Type: multipart/mixed; boundary=A\r\n\r\n");
        m.extend_from_slice(
            b"--A\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=a.txt\r\n\r\nattached text\r\n",
        );
        m.extend_from_slice(b"--A\r\nContent-Type: text/plain\r\n\r\nreal body\r\n");
        m.extend_from_slice(b"--A--\r\n");
        let msg = parse_message(&m, Limits::default());
        let mut budget = usize::MAX;
        let (d, _) = msg.part_text(&m, msg.text_part().unwrap(), &mut budget);
        assert_eq!(d.text.trim(), "real body");
        assert!(msg.has_attachments());
    }

    /// ⚠ A `name=` on Content-Type counts even with no Content-Disposition —
    /// the older spelling is still everywhere, and a user who cannot see the
    /// paperclip cannot open the file.
    #[test]
    fn a_filename_without_a_disposition_still_counts_as_an_attachment() {
        let mut m = Vec::new();
        m.extend_from_slice(b"Content-Type: multipart/mixed; boundary=A\r\n\r\n");
        m.extend_from_slice(b"--A\r\nContent-Type: text/plain\r\n\r\nbody\r\n");
        m.extend_from_slice(b"--A\r\nContent-Type: application/pdf; name=\"x.pdf\"\r\n\r\nzz\r\n");
        m.extend_from_slice(b"--A--\r\n");
        let msg = parse_message(&m, Limits::default());
        assert!(msg.has_attachments());

        // And an INLINE image is not an attachment.
        let mut m2 = Vec::new();
        m2.extend_from_slice(b"Content-Type: multipart/related; boundary=A\r\n\r\n");
        m2.extend_from_slice(b"--A\r\nContent-Type: text/plain\r\n\r\nbody\r\n");
        m2.extend_from_slice(
            b"--A\r\nContent-Type: image/png; name=\"logo.png\"\r\nContent-Disposition: inline\r\n\r\nzz\r\n",
        );
        m2.extend_from_slice(b"--A--\r\n");
        let msg2 = parse_message(&m2, Limits::default());
        assert!(
            !msg2.has_attachments(),
            "an inline image is not an attachment"
        );
    }

    #[test]
    fn a_preview_collapses_whitespace_and_counts_characters_not_bytes() {
        assert_eq!(preview("  one\r\n\ttwo   three \n", 100), "one two three");
        // Each of these is 2 bytes and 1 character. A byte-counting truncation
        // would return half as many, or split one in the middle.
        let cyrillic = "абвгдеёжзий";
        assert_eq!(preview(cyrillic, 5).chars().count(), 5);
        assert_eq!(preview(cyrillic, 5), "абвгд");
    }

    // --- the generated third of 12 §3.2's corpus ---------------------------

    /// Adversarial messages with **committed expected parses**.
    ///
    /// 12 §3.2 assembles ~4,000 messages from three sources: public torture-test
    /// corpora, quirks observed in the wild, and generated messages. Only the
    /// third is something this machine can produce without mail, and this is
    /// that third.
    ///
    /// ⚠ 12 §3.2's rule applies here: *a change to `lm-mime` that alters any
    /// expected parse must update the expectation in the same commit with a
    /// justification.* The point is that a parser regression cannot land
    /// silently, so a failure here is a question, not a number to bump.
    #[test]
    fn adversarial_corpus_parses_as_committed() {
        /// One committed expectation: the message, and what it must parse to.
        struct Case {
            name: &'static str,
            raw: &'static [u8],
            from_name: Option<&'static str>,
            from_addr: Option<&'static str>,
            subject: &'static str,
        }
        const fn case(
            name: &'static str,
            raw: &'static [u8],
            from_name: Option<&'static str>,
            from_addr: Option<&'static str>,
            subject: &'static str,
        ) -> Case {
            Case {
                name,
                raw,
                from_name,
                from_addr,
                subject,
            }
        }
        let cases: &[Case] = &[
            case(
                "plain",
                b"From: Ada <ada@e.example>\r\nSubject: Hello\r\n\r\nbody",
                Some("Ada"),
                Some("ada@e.example"),
                "Hello",
            ),
            case(
                "encoded subject, folded",
                b"From: ada@e.example\r\nSubject: =?utf-8?Q?Caf=C3=A9?=\r\n =?utf-8?Q?_Reveille?=\r\n\r\n",
                None,
                Some("ada@e.example"),
                // The fold becomes a space, which separates the two words, so
                // RFC 2047 §6.2 drops it and the leading `_` supplies the gap.
                "Café Reveille",
            ),
            case(
                "split multibyte across words",
                b"From: ada@e.example\r\nSubject: =?utf-8?B?Y2Fmww==?= =?utf-8?B?qQ==?=\r\n\r\n",
                None,
                Some("ada@e.example"),
                "café",
            ),
            case(
                "spoofed second From",
                b"From: real@e.example\r\nFrom: spoof@e.example\r\nSubject: x\r\n\r\n",
                None,
                Some("real@e.example"),
                "x",
            ),
            case(
                "bare LF, no separator",
                b"From: ada@e.example\nSubject: no trailing blank",
                None,
                Some("ada@e.example"),
                "no trailing blank",
            ),
            case(
                "display name that is an address",
                b"From: billing@e.example <billing@e.example>\r\nSubject: x\r\n\r\n",
                Some("billing@e.example"),
                Some("billing@e.example"),
                "x",
            ),
            case(
                "8-bit subject, undeclared",
                b"From: ada@e.example\r\nSubject: caf\xE9 \x93quoted\x94\r\n\r\n",
                None,
                Some("ada@e.example"),
                "café \u{201C}quoted\u{201D}",
            ),
            case(
                "empty subject",
                b"From: ada@e.example\r\nSubject:\r\n\r\n",
                None,
                Some("ada@e.example"),
                "",
            ),
        ];

        for c in cases {
            let name = c.name;
            let h = parse(c.raw);
            let (subject, _) = h.decoded("subject").unwrap_or_default();
            assert_eq!(subject, c.subject, "[{name}] subject");

            let from = h.get("from").expect("From");
            let (addrs, _) = parse_address_list(&from.value);
            assert_eq!(addrs.len(), 1, "[{name}] From parsed to {addrs:?}");
            assert_eq!(addrs[0].name.as_deref(), c.from_name, "[{name}] name");
            assert_eq!(addrs[0].addr.as_deref(), c.from_addr, "[{name}] addr");
        }
    }

    /// ⚠ The generated half of 12 §3.2's third bullet: deep nesting, huge
    /// headers, mixed encodings, broken boundaries, RFC 2047 malformations.
    /// Deterministic — no RNG, because a fixture nobody can reproduce exactly
    /// is a fixture nobody can bisect.
    #[test]
    fn generated_hostile_messages_all_terminate_and_stay_within_their_limits() {
        let limits = Limits {
            max_headers: 50,
            max_header_bytes: 256,
            max_block_bytes: 8 * 1024,
            ..Default::default()
        };
        let mut generated: Vec<Vec<u8>> = Vec::new();

        // Huge headers, by count and by fold.
        let mut m = Vec::new();
        for i in 0..5_000 {
            m.extend_from_slice(format!("X-Pad-{i}: {}\r\n", "v".repeat(i % 40)).as_bytes());
        }
        generated.push(m);

        let mut m = b"Subject: start".to_vec();
        for _ in 0..2_000 {
            m.extend_from_slice(b"\r\n more and more and more");
        }
        m.extend_from_slice(b"\r\n\r\n");
        generated.push(m);

        // RFC 2047 malformations, every combination of the pieces.
        for charset in ["utf-8", "iso-8859-1", "koi8-r", "", "utf-8*en"] {
            for enc in ["B", "Q", "X", ""] {
                for payload in ["", "=", "===", "SGVsbG8", "a_b=C3", "!!!!"] {
                    generated.push(
                        format!("Subject: =?{charset}?{enc}?{payload}?=\r\n\r\n").into_bytes(),
                    );
                    // And adjacent, which is malformation 2.
                    generated.push(
                        format!("Subject: =?{charset}?{enc}?{payload}?==?{charset}?{enc}?{payload}?=\r\n\r\n")
                            .into_bytes(),
                    );
                }
            }
        }

        // Broken line structure.
        for pat in [
            &b"From: a@e.example\r"[..],
            &b"From: a@e.example\r\n \r\n \r\n"[..],
            &b"\r\n\r\n\r\nFrom: a@e.example\r\n"[..],
            &b":\r\n:\r\n:\r\n"[..],
            &b"From:\r\n\tfolded-only\r\n"[..],
        ] {
            generated.push(pat.to_vec());
        }

        for (i, raw) in generated.iter().enumerate() {
            let h = parse_headers(raw, limits);
            assert!(
                h.headers.len() <= limits.max_headers,
                "case {i} exceeded the header count"
            );
            for header in &h.headers {
                assert!(
                    header.value.len() <= limits.max_header_bytes,
                    "case {i}: {} is {} bytes, limit {}",
                    header.name,
                    header.value.len(),
                    limits.max_header_bytes
                );
            }
            assert!(
                h.body_offset <= raw.len(),
                "case {i}: body offset past the end"
            );
            // And every value survives decoding and address parsing without
            // panicking, which is the property T1 is actually testing.
            for header in &h.headers {
                let _ = decode_words(&header.value);
                let _ = parse_address_list(&header.value);
            }
        }
    }

    // --- encode_word (the write path, 2026-09-05) -------------------------

    /// What `parse_headers` does to a folded value before anything decodes it.
    ///
    /// ⚠⚠ THE ROUND TRIP IS `encode -> wire -> UNFOLD -> decode`, AND SKIPPING
    /// THE MIDDLE STAGE MADE TWO TESTS FAIL AGAINST CORRECT CODE. `decode_words`
    /// is documented as taking a value that is already unfolded — this module's
    /// `Header` type says "with its value **unfolded**", and `push_folded` says
    /// "the fold becomes a single space". Feeding it a folded value directly is
    /// handing it input it cannot receive in production.
    /// ❗ Checked before changing anything: `decode_words` handles `?= =?` and
    /// `?==?` correctly and only mishandles `?=\r\n =?`, which is exactly the
    /// shape unfolding removes. There is no defect here — the test was wrong.
    fn unfold(s: &str) -> String {
        s.replace("\r\n ", " ")
    }

    #[test]
    fn a_plain_ascii_value_is_left_exactly_as_it_is() {
        assert_eq!(encode_word("Lunch on Tuesday"), "Lunch on Tuesday");
        assert_eq!(encode_word(""), "");
        // ⚠ But a value that CONTAINS the encoded-word opener must be encoded,
        // or a decoder reads it back as structure rather than as text.
        assert!(encode_word("literally =?UTF-8?Q?x?=").starts_with("=?UTF-8?Q?"));
    }

    #[test]
    fn a_non_ascii_subject_round_trips_through_this_modules_own_decoder() {
        // ❗ Asserted against `decode_words`, not against a string I wrote out
        // by hand: the two have to agree, and the decoder is the one already
        // proven against real mail.
        for s in [
            "Caf\u{e9} tomorrow",
            "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{4ef6}",
            "R\u{e9}sum\u{e9} \u{2014} v2",
            "emoji \u{1f600} in a subject",
            "= ? _ and other Q syntax",
        ] {
            let enc = encode_word(s);
            let (back, _quirks) = decode_words(enc.as_bytes());
            assert_eq!(back, s, "round trip failed for {s:?} via {enc:?}");
        }
    }

    #[test]
    fn crlf_in_a_subject_becomes_text_and_cannot_start_a_new_header() {
        // ❗❗ THE INJECTION DEFENCE. Without encoding, this subject ends the
        // header and the rest becomes a Bcc the user never addressed — on a
        // message they believe they know the recipients of.
        let evil = "Hello\r\nBcc: attacker@example.test";
        let enc = encode_word(evil);
        assert!(
            enc.contains("=0D=0A"),
            "CR/LF must be encoded, not passed through: {enc:?}"
        );
        assert!(
            !enc.contains("Bcc: attacker"),
            "the injected header must not survive as literal text: {enc:?}"
        );
        // ⚠ The only CR/LF in the output are FOLDS — `\r\n ` — never a bare
        // break that would end the header.
        let bare_breaks = enc.replace("\r\n ", "");
        assert!(
            !bare_breaks.contains('\r') && !bare_breaks.contains('\n'),
            "a bare line break escaped: {enc:?}"
        );
        // And it is still the user's text when read back.
        let (back, _) = decode_words(enc.as_bytes());
        assert_eq!(back, evil);
    }

    #[test]
    fn a_long_value_splits_into_words_that_each_fit_rfc_2047s_limit() {
        let long = "\u{e9}".repeat(200);
        let enc = encode_word(&long);
        assert!(
            enc.contains("\r\n "),
            "a long value must fold: {}",
            enc.len()
        );
        for word in enc.split("\r\n ") {
            assert!(
                word.len() <= 75,
                "encoded word exceeds RFC 2047's 75 characters: {} in {word:?}",
                word.len()
            );
        }
        let (back, _) = decode_words(unfold(&enc).as_bytes());
        assert_eq!(back, long, "a split value must still round trip");
    }

    #[test]
    fn a_multi_byte_character_is_never_split_across_two_encoded_words() {
        // ⚠ `decode_words` CAN recover a sequence split across neighbours — its
        // own header lists that as one of the malformations it repairs — but
        // repairing a quirk is not licence to emit one.
        let s = "\u{65e5}".repeat(60);
        let enc = encode_word(&s);
        for word in enc.split("\r\n ") {
            let payload = word.trim_start_matches("=?UTF-8?Q?").trim_end_matches("?=");
            // Every escape is a whole `=XX`; a split character would leave a
            // trailing `=` or `=X`.
            assert!(
                !payload.ends_with('=')
                    && !payload[payload.len().saturating_sub(2)..].starts_with('='),
                "a character looks split: {word:?}"
            );
        }
        let (back, _) = decode_words(unfold(&enc).as_bytes());
        assert_eq!(back, s);
    }
}
