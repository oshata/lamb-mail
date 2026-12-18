//! Bytes to typed responses.
//!
//! Two layers, because IMAP has two grammars in one protocol.
//!
//! **Structured responses are tokenised.** `FETCH`, `LIST`, `STATUS` and
//! friends are parenthesised and can be walked as an S-expression.
//!
//! **`resp-text` is not.** The tail of `OK` / `NO` / `BAD` / `BYE` / `PREAUTH`
//! is free-form human text that may contain unbalanced parentheses, quotes and
//! braces. Tokenising it would make `* NO Can't open "Inbox (old)` a parse
//! error instead of a message. It is scanned as raw bytes: an optional
//! `[BRACKETED CODE]`, then everything else verbatim.
//!
//! Getting this boundary wrong in either direction is a real failure mode —
//! lenient where the grammar is strict loses data, strict where it is free
//! turns a server's prose into a dropped connection.

use crate::reader::{Limits, Line, Piece};
use crate::response::{
    Address, Envelope, Fetch, FetchItem, ListItem, MailboxStatus, Response, ResponseCode, SExp,
    Section, Status, Untagged,
};
use crate::{Error, Result};

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// An unquoted word. Bracketed suffixes are glued on: `BODY[TEXT]<0>` is
    /// one token, because `[` and `]` are part of the item name in the FETCH
    /// grammar and splitting them would lose which section was returned.
    Atom(String),
    /// A quoted string or a literal, unquoted, bytes untouched.
    Str(Vec<u8>),
    Open,
    Close,
}

struct Lexer<'a> {
    pieces: &'a [Piece],
    pi: usize,
    bi: usize,
    limits: Limits,
    depth: usize,
    emitted: usize,
}

impl<'a> Lexer<'a> {
    fn new(line: &'a Line, limits: Limits, skip_first: usize) -> Self {
        Lexer {
            pieces: &line.pieces,
            pi: 0,
            bi: skip_first,
            limits,
            depth: 0,
            emitted: 0,
        }
    }

    fn next(&mut self) -> Result<Option<Token>> {
        loop {
            let Some(piece) = self.pieces.get(self.pi) else {
                return Ok(None);
            };
            let text = match piece {
                Piece::Literal(b) => {
                    // A literal reached without its `{n}` announcement being
                    // consumed cannot happen for well-formed input, but a
                    // literal IS a value, so emitting it is correct and
                    // erroring would be a parser bug rather than a server one.
                    self.pi += 1;
                    self.bi = 0;
                    return Ok(Some(self.count(Token::Str(b.clone()))?));
                }
                Piece::Text(b) => b,
            };
            if self.bi >= text.len() {
                self.pi += 1;
                self.bi = 0;
                continue;
            }
            let c = text[self.bi];
            match c {
                b' ' | b'\t' | b'\r' | b'\n' => {
                    self.bi += 1;
                    continue;
                }
                b'(' => {
                    self.bi += 1;
                    self.depth += 1;
                    if self.depth > self.limits.max_depth {
                        return Err(Error::TooDeep {
                            limit: self.limits.max_depth,
                        });
                    }
                    return Ok(Some(self.count(Token::Open)?));
                }
                b')' => {
                    self.bi += 1;
                    self.depth = self.depth.saturating_sub(1);
                    return Ok(Some(self.count(Token::Close)?));
                }
                b'"' => {
                    let s = self.scan_quoted(text)?;
                    return Ok(Some(self.count(Token::Str(s))?));
                }
                b'{' => {
                    if let Some(tok) = self.take_literal(text)? {
                        return Ok(Some(self.count(tok)?));
                    }
                    let a = self.scan_atom(text);
                    return Ok(Some(self.count(Token::Atom(a))?));
                }
                _ => {
                    let a = self.scan_atom(text);
                    return Ok(Some(self.count(Token::Atom(a))?));
                }
            }
        }
    }

    fn count(&mut self, t: Token) -> Result<Token> {
        self.emitted += 1;
        if self.emitted > self.limits.max_tokens {
            return Err(Error::TooManyTokens {
                limit: self.limits.max_tokens,
            });
        }
        Ok(t)
    }

    /// `"..."` with `\"` and `\\` escapes. RFC 3501 allows no others.
    fn scan_quoted(&mut self, text: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut i = self.bi + 1;
        while i < text.len() {
            match text[i] {
                b'\\' if i + 1 < text.len() => {
                    out.push(text[i + 1]);
                    i += 2;
                }
                b'"' => {
                    self.bi = i + 1;
                    return Ok(out);
                }
                b'\r' | b'\n' => break,
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        Err(Error::Malformed("unterminated quoted string"))
    }

    /// A `{n}` announcement whose payload is the next piece.
    ///
    /// Returns `Ok(None)` when this `{` is not an announcement — the caller
    /// then treats it as an ordinary atom character, which is what makes
    /// `* OK weird {text}` a message rather than a parse failure.
    fn take_literal(&mut self, text: &[u8]) -> Result<Option<Token>> {
        let rest = &text[self.bi..];
        let Some(close) = rest.iter().position(|&b| b == b'}') else {
            return Ok(None);
        };
        let digits = &rest[1..close];
        if digits.is_empty() || !digits.iter().all(|b| b.is_ascii_digit()) {
            return Ok(None);
        }
        // Must be the end of this physical line, and the next piece must be the
        // payload the reader already collected.
        let after = &rest[close + 1..];
        let is_eol = after == b"\r\n" || after == b"\n" || after.is_empty();
        if !is_eol {
            return Ok(None);
        }
        match self.pieces.get(self.pi + 1) {
            Some(Piece::Literal(b)) => {
                let out = b.clone();
                self.pi += 2;
                self.bi = 0;
                Ok(Some(Token::Str(out)))
            }
            _ => Ok(None),
        }
    }

    /// A word, with `[...]` and a trailing `<...>` glued on.
    fn scan_atom(&mut self, text: &[u8]) -> String {
        let start = self.bi;
        let mut i = self.bi;
        while i < text.len() {
            match text[i] {
                b' ' | b'\t' | b'\r' | b'\n' | b'(' | b')' | b'"' => break,
                b'[' => {
                    // ⚠ Depth-counted, because `BODY[HEADER.FIELDS (FROM)]`
                    // puts parentheses inside the brackets and a naive scan to
                    // the first `]` would split a section specifier in two.
                    let mut d = 0usize;
                    while i < text.len() {
                        match text[i] {
                            b'[' => d += 1,
                            b']' => {
                                d -= 1;
                                if d == 0 {
                                    i += 1;
                                    break;
                                }
                            }
                            b'\r' | b'\n' => break,
                            _ => {}
                        }
                        i += 1;
                    }
                    // An optional `<n>` origin marker follows the section.
                    if i < text.len() && text[i] == b'<' {
                        while i < text.len() && text[i] != b'>' {
                            i += 1;
                        }
                        if i < text.len() {
                            i += 1;
                        }
                    }
                    break;
                }
                _ => i += 1,
            }
        }
        self.bi = i;
        String::from_utf8_lossy(&text[start..i]).into_owned()
    }

    /// Everything remaining, as one S-expression list.
    fn rest_as_sexps(&mut self) -> Result<Vec<SExp>> {
        let mut out = Vec::new();
        while let Some(tok) = self.next()? {
            out.push(self.sexp_from(tok)?);
        }
        Ok(out)
    }

    fn sexp_from(&mut self, tok: Token) -> Result<SExp> {
        Ok(match tok {
            Token::Atom(a) if a.eq_ignore_ascii_case("NIL") => SExp::Nil,
            Token::Atom(a) => SExp::Atom(a),
            Token::Str(b) => SExp::String(b),
            // ⚠ This recurses, and `Limits::max_depth` is what bounds the
            // recursion — not merely the nesting. Every level needs an `Open`
            // token, and `next()` refuses to emit one past the bound, so the
            // stack depth here can never exceed it. Raising `max_depth` to a
            // large value therefore trades a parse error for a stack overflow.
            Token::Open => {
                let mut items = Vec::new();
                loop {
                    let Some(t) = self.next()? else {
                        return Err(Error::Malformed("unclosed list"));
                    };
                    if t == Token::Close {
                        break;
                    }
                    items.push(self.sexp_from(t)?);
                }
                SExp::List(items)
            }
            Token::Close => return Err(Error::Malformed("unbalanced `)`")),
        })
    }

    /// The next value, required to be present.
    fn value(&mut self) -> Result<SExp> {
        let Some(t) = self.next()? else {
            return Err(Error::Malformed("expected a value"));
        };
        self.sexp_from(t)
    }
}

// ---------------------------------------------------------------------------
// resp-text: raw, never tokenised
// ---------------------------------------------------------------------------

fn split_resp_text(rest: &[u8]) -> (Option<ResponseCode>, String) {
    let rest = trim(rest);
    if rest.first() != Some(&b'[') {
        return (None, lossy(rest));
    }
    // ⚠ Depth-counted. `[BADCHARSET ([UTF-8])]` nests, and scanning to the
    // first `]` would cut the code in half and leave `)]` as the message.
    let mut d = 0usize;
    let mut end = None;
    for (i, &c) in rest.iter().enumerate() {
        match c {
            b'[' => d += 1,
            b']' => {
                d -= 1;
                if d == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(end) = end else {
        // An unterminated `[` is text, not a code. A server that sends
        // `* OK [unclosed` has said something; refusing to read it would be
        // strictness with no safety behind it.
        return (None, lossy(rest));
    };
    let inside = &rest[1..end];
    let text = lossy(trim(&rest[end + 1..]));
    (Some(parse_code(inside)), text)
}

fn parse_code(inside: &[u8]) -> ResponseCode {
    let s = lossy(inside);
    let (name, args) = match s.find(' ') {
        Some(i) => (&s[..i], s[i + 1..].trim()),
        None => (s.as_str(), ""),
    };
    let up = name.to_ascii_uppercase();
    let words = |a: &str| -> Vec<String> {
        a.trim_matches(|c| c == '(' || c == ')')
            .split_whitespace()
            .map(|w| w.to_string())
            .collect()
    };
    match up.as_str() {
        "ALERT" => ResponseCode::Alert,
        "PARSE" => ResponseCode::Parse,
        "READ-ONLY" => ResponseCode::ReadOnly,
        "READ-WRITE" => ResponseCode::ReadWrite,
        "TRYCREATE" => ResponseCode::TryCreate,
        "CLOSED" => ResponseCode::Closed,
        "NOMODSEQ" => ResponseCode::NoModSeq,
        // ⚠ `UidSet::parse` skips unparseable elements rather than failing, so
        // a malformed set degrades to the UIDs it could read. That is the right
        // direction here: every UID it DOES report is one whose flag change was
        // refused, and treating the whole response as unreadable would turn a
        // partial refusal into a silent success.
        "MODIFIED" => ResponseCode::Modified(crate::UidSet::parse(args)),
        "CAPABILITY" => ResponseCode::Capability(words(args)),
        "PERMANENTFLAGS" => ResponseCode::PermanentFlags(words(args)),
        "UIDNEXT" => num32(args)
            .map(ResponseCode::UidNext)
            .unwrap_or_else(|| other(name, args)),
        "UIDVALIDITY" => num32(args)
            .map(ResponseCode::UidValidity)
            .unwrap_or_else(|| other(name, args)),
        "UNSEEN" => num32(args)
            .map(ResponseCode::Unseen)
            .unwrap_or_else(|| other(name, args)),
        "HIGHESTMODSEQ" => args
            .parse::<u64>()
            .ok()
            .map(ResponseCode::HighestModSeq)
            .unwrap_or_else(|| other(name, args)),
        "APPENDUID" => {
            let mut it = args.split_whitespace();
            match (it.next().and_then(|v| v.parse().ok()), it.next()) {
                (Some(uidvalidity), Some(uids)) => ResponseCode::AppendUid {
                    uidvalidity,
                    uids: uids.to_string(),
                },
                _ => other(name, args),
            }
        }
        "COPYUID" => {
            let mut it = args.split_whitespace();
            match (it.next().and_then(|v| v.parse().ok()), it.next(), it.next()) {
                (Some(uidvalidity), Some(from), Some(to)) => ResponseCode::CopyUid {
                    uidvalidity,
                    from: from.to_string(),
                    to: to.to_string(),
                },
                _ => other(name, args),
            }
        }
        _ => other(name, args),
    }
}

fn other(name: &str, args: &str) -> ResponseCode {
    ResponseCode::Other {
        name: name.to_ascii_uppercase(),
        args: args.to_string(),
    }
}

fn num32(s: &str) -> Option<u32> {
    s.trim().parse().ok()
}

fn trim(b: &[u8]) -> &[u8] {
    let mut s = 0;
    let mut e = b.len();
    while s < e && (b[s] == b' ' || b[s] == b'\t') {
        s += 1;
    }
    while e > s && matches!(b[e - 1], b' ' | b'\t' | b'\r' | b'\n') {
        e -= 1;
    }
    &b[s..e]
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn status_of(word: &str) -> Option<Status> {
    Some(match word.to_ascii_uppercase().as_str() {
        "OK" => Status::Ok,
        "NO" => Status::No,
        "BAD" => Status::Bad,
        "BYE" => Status::Bye,
        "PREAUTH" => Status::PreAuth,
        _ => return None,
    })
}

/// The first space-delimited word of `b`, and the offset just past it.
fn word_at(b: &[u8], from: usize) -> (String, usize) {
    let mut s = from;
    while s < b.len() && b[s] == b' ' {
        s += 1;
    }
    let mut e = s;
    while e < b.len() && !matches!(b[e], b' ' | b'\r' | b'\n') {
        e += 1;
    }
    (lossy(&b[s..e]), e)
}

// ---------------------------------------------------------------------------
// The entry point
// ---------------------------------------------------------------------------

/// Parse one complete response line.
pub fn parse_response(line: &Line, limits: Limits) -> Result<Response> {
    let Some(Piece::Text(head)) = line.pieces.first() else {
        return Err(Error::Malformed("response did not begin with text"));
    };
    if trim(head).is_empty() && line.pieces.len() == 1 {
        return Err(Error::Malformed("empty response line"));
    }

    let (first, after_first) = word_at(head, 0);

    if first == "+" {
        return Ok(Response::Continuation {
            text: lossy(trim(&head[after_first.min(head.len())..])),
        });
    }
    // A bare `+` with no space is legal and Dovecot sends `+ idling`; a server
    // that sends only `+\r\n` must not be a parse error.
    if first.starts_with('+') && first.len() == 1 {
        return Ok(Response::Continuation {
            text: String::new(),
        });
    }

    if first == "*" {
        return parse_untagged(line, head, after_first, limits).map(Response::Untagged);
    }

    // Tagged.
    let (word, after) = word_at(head, after_first);
    let Some(status) = status_of(&word) else {
        return Err(Error::Malformed("tagged response without OK/NO/BAD"));
    };
    let (code, text) = split_resp_text(&head[after.min(head.len())..]);
    Ok(Response::Tagged {
        tag: first,
        status,
        code,
        text,
    })
}

fn parse_untagged(line: &Line, head: &[u8], from: usize, limits: Limits) -> Result<Untagged> {
    let (word, after) = word_at(head, from);
    if word.is_empty() {
        return Err(Error::Malformed("untagged response with no content"));
    }

    if let Some(status) = status_of(&word) {
        let (code, text) = split_resp_text(&head[after.min(head.len())..]);
        return Ok(Untagged::Status { status, code, text });
    }

    // `* <n> EXISTS|RECENT|EXPUNGE|FETCH`
    if let Ok(n) = word.parse::<u32>() {
        let (kind, after_kind) = word_at(head, after);
        return match kind.to_ascii_uppercase().as_str() {
            "EXISTS" => Ok(Untagged::Exists(n)),
            "RECENT" => Ok(Untagged::Recent(n)),
            "EXPUNGE" => Ok(Untagged::Expunge(n)),
            "FETCH" => {
                let mut lex = Lexer::new(line, limits, after_kind);
                Ok(Untagged::Fetch(parse_fetch(n, &mut lex)?))
            }
            _ => Ok(Untagged::Other {
                name: kind,
                rest: lossy(trim(&head[after_kind.min(head.len())..])),
            }),
        };
    }

    let rest = &head[after.min(head.len())..];
    let up = word.to_ascii_uppercase();
    match up.as_str() {
        "CAPABILITY" => Ok(Untagged::Capability(
            lossy(trim(rest))
                .split_whitespace()
                .map(|s| s.to_string())
                .collect(),
        )),
        "ENABLED" => Ok(Untagged::Enabled(
            lossy(trim(rest))
                .split_whitespace()
                .map(|s| s.to_string())
                .collect(),
        )),
        "SEARCH" | "SORT" => Ok(Untagged::Search(
            lossy(trim(rest))
                .split_whitespace()
                .filter_map(|s| s.parse().ok())
                .collect(),
        )),
        "FLAGS" => {
            let mut lex = Lexer::new(line, limits, after);
            Ok(Untagged::Flags(atoms(&lex.value()?)))
        }
        "LIST" | "LSUB" | "XLIST" => {
            let mut lex = Lexer::new(line, limits, after);
            let item = parse_list_item(&mut lex)?;
            Ok(if up == "LSUB" {
                Untagged::Lsub(item)
            } else {
                Untagged::List(item)
            })
        }
        "STATUS" => {
            let mut lex = Lexer::new(line, limits, after);
            Ok(Untagged::MailboxStatus(parse_status(&mut lex)?))
        }
        "NAMESPACE" => {
            let mut lex = Lexer::new(line, limits, after);
            Ok(Untagged::Namespace(lex.rest_as_sexps()?))
        }
        // RFC 4731. `* ESEARCH (TAG "a0004") UID ALL 1:4,7`
        //
        // ⚠ The correlator `(TAG "…")` is OPTIONAL and is skipped rather than
        // matched: this client sends one command at a time and waits for its
        // tagged completion, so there is no second search whose result this
        // could be confused with. A pipelining client would have to check it.
        // ⚠ Return items other than ALL — MIN, MAX, COUNT, MODSEQ — are
        // ignored rather than rejected, for the reason `Untagged::Other` gives:
        // a server may return more than was asked for, and failing here would
        // turn an extension into a dropped connection.
        "ESEARCH" => {
            let t = lossy(trim(rest));
            // Skip a leading parenthesised correlator, if there is one.
            let body = match t.strip_prefix('(') {
                Some(r) => match r.find(')') {
                    Some(i) => r[i + 1..].trim_start().to_string(),
                    None => r.to_string(),
                },
                None => t,
            };
            let mut uid = false;
            let mut all = None;
            let mut it = body.split_whitespace();
            while let Some(tok) = it.next() {
                match tok.to_ascii_uppercase().as_str() {
                    "UID" => uid = true,
                    "ALL" => all = it.next().map(|v| v.to_string()),
                    // MIN/MAX/COUNT/MODSEQ each take one value; stepping over
                    // it keeps the loop aligned with the remaining items.
                    "MIN" | "MAX" | "COUNT" | "MODSEQ" => {
                        let _ = it.next();
                    }
                    _ => {}
                }
            }
            Ok(Untagged::ESearch { uid, all })
        }
        "VANISHED" => {
            let t = trim(rest);
            let (earlier, uids) = match t.strip_prefix(b"(EARLIER)".as_slice()) {
                Some(r) => (true, lossy(trim(r))),
                None => (false, lossy(t)),
            };
            Ok(Untagged::Vanished { earlier, uids })
        }
        _ => Ok(Untagged::Other {
            name: word,
            rest: lossy(trim(rest)),
        }),
    }
}

fn atoms(v: &SExp) -> Vec<String> {
    match v {
        SExp::List(items) => items
            .iter()
            .filter_map(|i| match i {
                SExp::Atom(a) => Some(a.clone()),
                SExp::String(b) => Some(lossy(b)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_list_item(lex: &mut Lexer<'_>) -> Result<ListItem> {
    let attributes = atoms(&lex.value()?);
    let delim = lex.value()?;
    let delimiter = delim
        .as_bytes()
        .and_then(|b| b.first().copied())
        .map(|b| b as char);
    let name = lex
        .value()?
        .as_bytes()
        .map(|b| b.to_vec())
        .ok_or(Error::Malformed("LIST without a mailbox name"))?;
    Ok(ListItem {
        attributes,
        delimiter,
        name,
    })
}

fn parse_status(lex: &mut Lexer<'_>) -> Result<MailboxStatus> {
    let mailbox = lex
        .value()?
        .as_bytes()
        .map(|b| b.to_vec())
        .ok_or(Error::Malformed("STATUS without a mailbox name"))?;
    let items = lex.value()?;
    let mut out = MailboxStatus {
        mailbox,
        ..Default::default()
    };
    if let SExp::List(list) = items {
        let mut i = 0;
        while i + 1 < list.len() {
            let name = list[i].as_atom().unwrap_or("").to_ascii_uppercase();
            let val = list[i + 1].as_number();
            match name.as_str() {
                "MESSAGES" => out.messages = val.map(|v| v as u32),
                "RECENT" => out.recent = val.map(|v| v as u32),
                "UIDNEXT" => out.uidnext = val.map(|v| v as u32),
                "UIDVALIDITY" => out.uidvalidity = val.map(|v| v as u32),
                "UNSEEN" => out.unseen = val.map(|v| v as u32),
                "SIZE" => out.size = val,
                "HIGHESTMODSEQ" => out.highest_modseq = val,
                _ => {}
            }
            i += 2;
        }
    }
    Ok(out)
}

fn parse_fetch(seq: u32, lex: &mut Lexer<'_>) -> Result<Fetch> {
    let Some(Token::Open) = lex.next()? else {
        return Err(Error::Malformed("FETCH without a data list"));
    };
    let mut items = Vec::new();
    loop {
        let Some(tok) = lex.next()? else {
            return Err(Error::Malformed("unterminated FETCH data list"));
        };
        if tok == Token::Close {
            break;
        }
        let Token::Atom(name) = tok else {
            return Err(Error::Malformed("FETCH item name was not an atom"));
        };
        items.push(parse_fetch_item(&name, lex)?);
    }
    Ok(Fetch { seq, items })
}

fn parse_fetch_item(name: &str, lex: &mut Lexer<'_>) -> Result<FetchItem> {
    let up = name.to_ascii_uppercase();

    // `BODY[...]` and `BINARY[...]` carry their section in the item name.
    if let Some(open) = up.find('[') {
        let head = &up[..open];
        if head == "BODY" || head == "BINARY" {
            let section = parse_section(&name[open..]);
            let value = lex.value()?;
            return Ok(FetchItem::Body {
                section,
                data: value.as_bytes().map(|b| b.to_vec()),
            });
        }
    }

    Ok(match up.as_str() {
        "UID" => FetchItem::Uid(
            lex.value()?
                .as_number()
                .ok_or(Error::Malformed("UID was not a number"))? as u32,
        ),
        "FLAGS" => FetchItem::Flags(atoms(&lex.value()?)),
        "INTERNALDATE" => FetchItem::InternalDate(
            lex.value()?
                .as_bytes()
                .map(|b| b.to_vec())
                .unwrap_or_default(),
        ),
        "RFC822.SIZE" => FetchItem::Rfc822Size(
            lex.value()?
                .as_number()
                .ok_or(Error::Malformed("RFC822.SIZE was not a number"))?,
        ),
        "ENVELOPE" => FetchItem::Envelope(parse_envelope(&lex.value()?)),
        "BODY" | "BODYSTRUCTURE" => FetchItem::BodyStructure {
            extended: up == "BODYSTRUCTURE",
            value: lex.value()?,
        },
        "MODSEQ" => {
            // Always `(n)`, a one-element list, per RFC 7162.
            let v = lex.value()?;
            let n = match &v {
                SExp::List(l) => l.first().and_then(|x| x.as_number()),
                other => other.as_number(),
            };
            FetchItem::ModSeq(n.ok_or(Error::Malformed("MODSEQ was not a number"))?)
        }
        _ => FetchItem::Other {
            name: name.to_string(),
            value: lex.value()?,
        },
    })
}

fn parse_section(bracketed: &str) -> Section {
    // `[TEXT]<0>` -> spec "TEXT", origin 0
    let after_open = &bracketed[1..];
    let close = after_open.rfind(']').unwrap_or(after_open.len());
    let spec = after_open[..close].to_string();
    let origin = after_open
        .get(close + 1..)
        .and_then(|s| s.strip_prefix('<'))
        .and_then(|s| s.strip_suffix('>'))
        .and_then(|s| s.parse().ok());
    Section { spec, origin }
}

fn parse_envelope(v: &SExp) -> Envelope {
    let SExp::List(f) = v else {
        return Envelope::default();
    };
    let s = |i: usize| f.get(i).and_then(|x| x.as_bytes()).map(|b| b.to_vec());
    let a = |i: usize| f.get(i).map(addresses).unwrap_or_default();
    Envelope {
        date: s(0),
        subject: s(1),
        from: a(2),
        sender: a(3),
        reply_to: a(4),
        to: a(5),
        cc: a(6),
        bcc: a(7),
        in_reply_to: s(8),
        message_id: s(9),
    }
}

fn addresses(v: &SExp) -> Vec<Address> {
    let SExp::List(items) = v else {
        return Vec::new();
    };
    items
        .iter()
        .map(|it| {
            let SExp::List(f) = it else {
                return Address::default();
            };
            let g = |i: usize| f.get(i).and_then(|x| x.as_bytes()).map(|b| b.to_vec());
            Address {
                name: g(0),
                adl: g(1),
                mailbox: g(2),
                host: g(3),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::Reader;
    use std::io::Cursor;

    /// Parse one line of canned bytes.
    fn p(s: &str) -> Response {
        let mut r = Reader::new(Cursor::new(s.as_bytes().to_vec()));
        let line = r.read_line().expect("reads");
        parse_response(&line, Limits::default()).expect("parses")
    }

    fn err(s: &str) -> Error {
        let mut r = Reader::new(Cursor::new(s.as_bytes().to_vec()));
        match r.read_line() {
            Ok(line) => parse_response(&line, Limits::default()).expect_err("should fail"),
            Err(e) => e,
        }
    }

    // -- resp-text, which is deliberately not tokenised ------------------

    #[test]
    fn resp_text_may_contain_unbalanced_structure() {
        // ⚠ The reason resp-text is scanned rather than lexed. A real server
        // quoting a mailbox name into an error message produces exactly this,
        // and a tokenising parser turns the message into a dropped connection.
        let Response::Tagged { text, code, .. } = p("a1 NO Can't open \"Inbox (old)\r\n") else {
            panic!("expected tagged")
        };
        assert_eq!(code, None);
        assert_eq!(text, "Can't open \"Inbox (old)");
    }

    #[test]
    fn a_bracketed_code_may_itself_nest() {
        // `[BADCHARSET ([UTF-8])]` — scanning to the FIRST `]` cuts the code in
        // half and leaves `)]` as the human text.
        let Response::Tagged { code, text, .. } = p("a1 NO [BADCHARSET ([UTF-8])] nope\r\n") else {
            panic!("expected tagged")
        };
        assert_eq!(
            code,
            Some(ResponseCode::Other {
                name: "BADCHARSET".into(),
                args: "([UTF-8])".into()
            })
        );
        assert_eq!(text, "nope");
    }

    #[test]
    fn an_unterminated_bracket_is_text_not_a_code() {
        let Response::Tagged { code, text, .. } = p("a1 OK [unclosed forever\r\n") else {
            panic!("expected tagged")
        };
        assert_eq!(code, None);
        assert_eq!(text, "[unclosed forever");
    }

    #[test]
    fn known_codes_are_typed_and_unknown_ones_are_kept() {
        use ResponseCode::*;
        let cases: Vec<(&str, ResponseCode)> = vec![
            ("a1 OK [ALERT] x\r\n", Alert),
            ("a1 OK [READ-ONLY] x\r\n", ReadOnly),
            ("a1 OK [READ-WRITE] x\r\n", ReadWrite),
            ("a1 OK [TRYCREATE] x\r\n", TryCreate),
            ("a1 OK [CLOSED] x\r\n", Closed),
            ("a1 OK [NOMODSEQ] x\r\n", NoModSeq),
            ("a1 OK [UIDNEXT 42] x\r\n", UidNext(42)),
            ("a1 OK [UIDVALIDITY 7] x\r\n", UidValidity(7)),
            ("a1 OK [UNSEEN 3] x\r\n", Unseen(3)),
            ("a1 OK [HIGHESTMODSEQ 90210] x\r\n", HighestModSeq(90210)),
            (
                "a1 OK [APPENDUID 1 9] x\r\n",
                AppendUid {
                    uidvalidity: 1,
                    uids: "9".into(),
                },
            ),
            (
                "a1 OK [COPYUID 1 2 3] x\r\n",
                CopyUid {
                    uidvalidity: 1,
                    from: "2".into(),
                    to: "3".into(),
                },
            ),
            (
                "a1 OK [XVENDOR banana] x\r\n",
                Other {
                    name: "XVENDOR".into(),
                    args: "banana".into(),
                },
            ),
        ];
        for (input, want) in cases {
            let Response::Tagged { code, .. } = p(input) else {
                panic!("expected tagged for {input:?}")
            };
            assert_eq!(code, Some(want), "for {input:?}");
        }
    }

    #[test]
    fn a_code_with_a_non_numeric_argument_degrades_rather_than_failing() {
        // A server sending `[UIDNEXT lots]` is broken, but the response still
        // carries a completion the caller needs.
        let Response::Tagged { code, .. } = p("a1 OK [UIDNEXT lots] x\r\n") else {
            panic!("expected tagged")
        };
        assert!(matches!(code, Some(ResponseCode::Other { .. })));
    }

    #[test]
    fn response_code_names_are_case_insensitive() {
        let Response::Tagged { code, .. } = p("a1 OK [uidvalidity 5] x\r\n") else {
            panic!("expected tagged")
        };
        assert_eq!(code, Some(ResponseCode::UidValidity(5)));
    }

    // -- the lexer -------------------------------------------------------

    #[test]
    fn quoted_strings_honour_the_two_legal_escapes() {
        let Response::Untagged(Untagged::List(item)) = p("* LIST () \"/\" \"a\\\"b\\\\c\"\r\n")
        else {
            panic!("expected LIST")
        };
        assert_eq!(item.name, b"a\"b\\c");
    }

    #[test]
    fn nil_is_not_the_string_nil() {
        // ⚠ RFC 3501 distinguishes an absent value from a present empty one,
        // and the list UI shows those differently. Collapsing them here would
        // make a message with a literal `"NIL"` subject indistinguishable from
        // one with no subject.
        let Response::Untagged(Untagged::List(item)) = p("* LIST () NIL \"x\"\r\n") else {
            panic!("expected LIST")
        };
        assert_eq!(item.delimiter, None, "NIL separator is absent, not '\\0'");

        let Response::Untagged(Untagged::List(item2)) = p("* LIST () \"NIL\" \"x\"\r\n") else {
            panic!("expected LIST")
        };
        assert_eq!(item2.delimiter, Some('N'), "a quoted NIL is the text NIL");
    }

    #[test]
    fn a_section_specifier_keeps_its_internal_parentheses() {
        // `BODY[HEADER.FIELDS (FROM SUBJECT)]` — scanning to the first `]`
        // would be fine, but scanning to the first `)` would not, and neither
        // would splitting on the space inside the brackets.
        let Response::Untagged(Untagged::Fetch(f)) =
            p("* 1 FETCH (BODY[HEADER.FIELDS (FROM SUBJECT)] {2}\r\nhi)\r\n")
        else {
            panic!("expected FETCH")
        };
        match &f.items[0] {
            FetchItem::Body { section, data } => {
                assert_eq!(section.spec, "HEADER.FIELDS (FROM SUBJECT)");
                assert_eq!(section.origin, None);
                assert_eq!(data.as_deref(), Some(&b"hi"[..]));
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn an_empty_section_is_the_whole_message() {
        let Response::Untagged(Untagged::Fetch(f)) = p("* 1 FETCH (BODY[] {1}\r\nx)\r\n") else {
            panic!("expected FETCH")
        };
        match &f.items[0] {
            FetchItem::Body { section, .. } => assert_eq!(section.spec, ""),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn a_section_may_be_nil() {
        // A server answering NIL for a section the message does not have.
        let Response::Untagged(Untagged::Fetch(f)) = p("* 1 FETCH (BODY[9] NIL)\r\n") else {
            panic!("expected FETCH")
        };
        match &f.items[0] {
            FetchItem::Body { data, .. } => assert_eq!(*data, None),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn brace_text_that_is_not_a_literal_is_an_atom() {
        // `{` only announces a literal at end of line with a payload behind it.
        let Response::Untagged(Untagged::Status { text, .. }) = p("* OK weird {text} here\r\n")
        else {
            panic!("expected status")
        };
        assert_eq!(text, "weird {text} here");
    }

    // -- untagged dispatch -----------------------------------------------

    #[test]
    fn numeric_untagged_responses_are_distinguished() {
        assert!(matches!(
            p("* 23 EXISTS\r\n"),
            Response::Untagged(Untagged::Exists(23))
        ));
        assert!(matches!(
            p("* 4 RECENT\r\n"),
            Response::Untagged(Untagged::Recent(4))
        ));
        assert!(matches!(
            p("* 9 EXPUNGE\r\n"),
            Response::Untagged(Untagged::Expunge(9))
        ));
    }

    /// RFC 4731, in the shape a REAL Dovecot sent it on 2026-08-31 when the
    /// live fixture was re-recorded: `* ESEARCH (TAG "a0004") UID ALL 1:4`.
    #[test]
    fn esearch_carries_a_range_set_and_says_whether_it_is_uids() {
        let Response::Untagged(Untagged::ESearch { uid, all }) =
            p("* ESEARCH (TAG \"a0004\") UID ALL 1:4,7:9\r\n")
        else {
            panic!("expected ESEARCH")
        };
        assert!(uid, "the UID marker decides whether these are UIDs at all");
        assert_eq!(all.as_deref(), Some("1:4,7:9"));
    }

    /// ⚠ The empty result. RFC 4731 OMITS the ALL item rather than sending it
    /// empty, so this must parse as "no matches" — reading it as a failure
    /// would turn an empty mailbox into a sync error.
    #[test]
    fn esearch_with_no_matches_omits_all_rather_than_sending_it_empty() {
        let Response::Untagged(Untagged::ESearch { uid, all }) =
            p("* ESEARCH (TAG \"a0004\") UID\r\n")
        else {
            panic!("expected ESEARCH")
        };
        assert!(uid);
        assert_eq!(all, None);
    }

    /// ⚠ A sequence-number ESEARCH must NOT be mistaken for a UID one: the
    /// numbers look identical and mean different messages.
    #[test]
    fn esearch_without_the_uid_marker_is_not_uids() {
        let Response::Untagged(Untagged::ESearch { uid, all }) =
            p("* ESEARCH (TAG \"a1\") ALL 1:4\r\n")
        else {
            panic!("expected ESEARCH")
        };
        assert!(!uid);
        assert_eq!(all.as_deref(), Some("1:4"));
    }

    /// Return items this client never asks for are stepped over rather than
    /// confusing the ones it does — MIN/MAX/COUNT each carry a value.
    #[test]
    fn esearch_ignores_return_items_it_did_not_ask_for() {
        let Response::Untagged(Untagged::ESearch { uid, all }) =
            p("* ESEARCH (TAG \"a1\") UID MIN 1 MAX 9 COUNT 4 ALL 1:4\r\n")
        else {
            panic!("expected ESEARCH")
        };
        assert!(uid);
        assert_eq!(all.as_deref(), Some("1:4"));
    }

    /// The correlator is optional in the grammar, and a server that omits it
    /// still has to be read.
    #[test]
    fn esearch_without_a_correlator_still_parses() {
        let Response::Untagged(Untagged::ESearch { all, .. }) = p("* ESEARCH UID ALL 2:5\r\n")
        else {
            panic!("expected ESEARCH")
        };
        assert_eq!(all.as_deref(), Some("2:5"));
    }

    #[test]
    fn a_numeric_untagged_response_we_do_not_know_is_kept() {
        let Response::Untagged(Untagged::Other { name, .. }) = p("* 5 XSOMETHING a b\r\n") else {
            panic!("expected Other")
        };
        assert_eq!(name, "XSOMETHING");
    }

    #[test]
    fn lsub_and_list_are_not_the_same_response() {
        // They share a shape and mean different things: LIST is what exists,
        // LSUB is what the user subscribed to.
        assert!(matches!(
            p("* LSUB () \"/\" x\r\n"),
            Response::Untagged(Untagged::Lsub(_))
        ));
        assert!(matches!(
            p("* LIST () \"/\" x\r\n"),
            Response::Untagged(Untagged::List(_))
        ));
    }

    #[test]
    fn an_empty_search_result_is_an_empty_list_not_an_error() {
        let Response::Untagged(Untagged::Search(ids)) = p("* SEARCH\r\n") else {
            panic!("expected SEARCH")
        };
        assert!(ids.is_empty());
    }

    #[test]
    fn vanished_separates_the_earlier_marker_from_the_uid_set() {
        let Response::Untagged(Untagged::Vanished { earlier, uids }) =
            p("* VANISHED (EARLIER) 1:3,7,9:11\r\n")
        else {
            panic!("expected VANISHED")
        };
        assert!(earlier);
        assert_eq!(uids, "1:3,7,9:11");

        let Response::Untagged(Untagged::Vanished { earlier, uids }) = p("* VANISHED 5\r\n") else {
            panic!("expected VANISHED")
        };
        assert!(!earlier);
        assert_eq!(uids, "5");
    }

    #[test]
    fn a_continuation_may_carry_text_or_nothing() {
        assert!(matches!(p("+ idling\r\n"), Response::Continuation { .. }));
        let Response::Continuation { text } = p("+\r\n") else {
            panic!("expected continuation")
        };
        assert_eq!(text, "");
    }

    #[test]
    fn status_words_are_case_insensitive() {
        let Response::Tagged { status, .. } = p("a1 ok fine\r\n") else {
            panic!("expected tagged")
        };
        assert_eq!(status, Status::Ok);
    }

    // -- envelope --------------------------------------------------------

    #[test]
    fn an_envelope_with_nil_address_lists_yields_empty_vectors() {
        let Response::Untagged(Untagged::Fetch(f)) = p(
            "* 1 FETCH (ENVELOPE (\"date\" \"subj\" ((\"N\" NIL \"m\" \"h\")) \
             NIL NIL NIL NIL NIL NIL \"<id>\"))\r\n",
        ) else {
            panic!("expected FETCH")
        };
        let FetchItem::Envelope(e) = &f.items[0] else {
            panic!("expected envelope")
        };
        assert_eq!(e.from.len(), 1);
        assert_eq!(e.from[0].name.as_deref(), Some(&b"N"[..]));
        assert!(e.to.is_empty(), "a NIL address list is empty, not an error");
        assert_eq!(e.message_id.as_deref(), Some(&b"<id>"[..]));
        assert_eq!(e.in_reply_to, None);
    }

    #[test]
    fn a_short_envelope_does_not_panic() {
        // A server sending fewer than ten fields is broken; losing the
        // connection over it would be worse than reading what is there.
        let Response::Untagged(Untagged::Fetch(f)) = p("* 1 FETCH (ENVELOPE (\"d\" \"s\"))\r\n")
        else {
            panic!("expected FETCH")
        };
        let FetchItem::Envelope(e) = &f.items[0] else {
            panic!("expected envelope")
        };
        assert_eq!(e.subject.as_deref(), Some(&b"s"[..]));
        assert!(e.from.is_empty());
    }

    // -- errors ----------------------------------------------------------

    #[test]
    fn a_tagged_response_without_a_status_word_is_malformed() {
        assert!(matches!(err("a1 NOTASTATUS x\r\n"), Error::Malformed(_)));
    }

    #[test]
    fn an_unclosed_list_is_malformed() {
        assert!(matches!(err("* 1 FETCH (UID 1\r\n"), Error::Malformed(_)));
    }

    #[test]
    fn an_unterminated_quoted_string_is_malformed() {
        assert!(matches!(
            err("* LIST () \"/\" \"open\r\n"),
            Error::Malformed(_)
        ));
    }
}
