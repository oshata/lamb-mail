//! The byte layer: physical lines, literals, and every bound that stops a
//! hostile peer from costing us unbounded time or memory.

use crate::{Error, Result};
use std::io::Read;

/// The bounds. Every one of them exists because without it some input makes
/// this crate run forever or allocate without limit — see the note on each.
///
/// ⚠ These are *protocol* bounds, not preferences. Relaxing one is a decision
/// about what a malicious server is allowed to do to us.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Longest single physical line, excluding literal payloads.
    ///
    /// Without it, a server that sends bytes forever and never a CRLF makes
    /// [`Reader::read_line`] never return.
    pub max_line: usize,
    /// Largest literal we will accept, checked against the DECLARED length
    /// before any payload byte is read.
    pub max_literal: u64,
    /// Largest total size of one logical line, literals included.
    ///
    /// ⚠ Not redundant with `max_literal`: a server can send many small
    /// literals on ONE logical line, each individually legal, and without this
    /// the line grows without bound. `max_literal` bounds one piece;
    /// this bounds the sum.
    pub max_response: u64,
    /// Deepest parenthesis nesting. BODYSTRUCTURE nests once per multipart
    /// level, so real mail reaches single digits; the bound is for the
    /// message that is 10,000 levels deep on purpose.
    pub max_depth: usize,
    /// Most tokens in one response line.
    pub max_tokens: usize,
    /// Most untagged responses accepted while one command is outstanding.
    ///
    /// ⚠ This is the bound that turns an endlessly-chattering server into an
    /// error instead of a hang. Unsolicited untagged responses are legal at
    /// nearly any point (04 §2.5 depends on that), so nothing in the grammar
    /// distinguishes "a busy mailbox" from "a peer that will never send my
    /// tag". Only a count does.
    pub max_untagged: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_line: 64 * 1024,
            max_literal: 32 * 1024 * 1024,
            max_response: 64 * 1024 * 1024,
            max_depth: 64,
            max_tokens: 64 * 1024,
            max_untagged: 4096,
        }
    }
}

/// One span of a logical line.
///
/// The distinction is load-bearing rather than decorative: bytes that arrived
/// as a literal are DATA and must never be re-lexed. A message body containing
/// `)` or `"` would otherwise close a list or open a string that the server
/// never wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Line text, as sent, including the trailing CRLF of the last piece.
    Text(Vec<u8>),
    /// A literal payload, exactly `n` bytes, uninterpreted.
    Literal(Vec<u8>),
}

/// A complete server response line, with literals spliced in as themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub pieces: Vec<Piece>,
}

impl Line {
    /// The line with literals substituted, for tests and error messages.
    ///
    /// ⚠ Lossy on purpose — a literal containing CRLF becomes indistinguishable
    /// from line structure. Never parse this; parse [`Line::pieces`].
    pub fn to_lossy_string(&self) -> String {
        let mut out = String::new();
        for p in &self.pieces {
            let b = match p {
                Piece::Text(b) | Piece::Literal(b) => b,
            };
            out.push_str(&String::from_utf8_lossy(b));
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.pieces.iter().all(|p| match p {
            Piece::Text(b) | Piece::Literal(b) => b.is_empty(),
        })
    }
}

/// A buffered, literal-aware reader over any byte source.
///
/// Deliberately its own buffering rather than [`std::io::BufReader`], because
/// the limits have to be enforced *while* filling rather than after: a line
/// that will exceed `max_line` must fail at the bound, not once it has been
/// accumulated.
pub struct Reader<R> {
    inner: R,
    buf: Vec<u8>,
    /// Index of the first unconsumed byte in `buf`.
    pos: usize,
    limits: Limits,
    eof: bool,
}

const FILL_CHUNK: usize = 8 * 1024;

impl<R: Read> Reader<R> {
    pub fn new(inner: R) -> Self {
        Self::with_limits(inner, Limits::default())
    }

    pub fn with_limits(inner: R, limits: Limits) -> Self {
        Reader {
            inner,
            buf: Vec::new(),
            pos: 0,
            limits,
            eof: false,
        }
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Bytes buffered but not yet consumed. Used by tests to prove the reader
    /// left the stream where it said it did.
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn compact(&mut self) {
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
    }

    /// Pull more bytes. Returns false at end of stream.
    fn fill(&mut self) -> Result<bool> {
        if self.eof {
            return Ok(false);
        }
        self.compact();
        let start = self.buf.len();
        self.buf.resize(start + FILL_CHUNK, 0);
        let n = match self.inner.read(&mut self.buf[start..]) {
            Ok(n) => n,
            Err(e) => {
                self.buf.truncate(start);
                return Err(Error::Io(e));
            }
        };
        self.buf.truncate(start + n);
        if n == 0 {
            self.eof = true;
            return Ok(false);
        }
        Ok(true)
    }

    /// One physical line including its terminator.
    ///
    /// Accepts bare LF as well as CRLF. Real servers are not the problem here —
    /// an adversarial one is, and refusing a bare LF would only mean the caller
    /// sees `Malformed` instead of the response the peer intended, which
    /// changes nothing about safety and loses a diagnostic.
    fn read_physical_line(&mut self) -> Result<Vec<u8>> {
        let mut searched = 0usize;
        loop {
            let avail = &self.buf[self.pos..];
            if let Some(i) = avail[searched..].iter().position(|&b| b == b'\n') {
                let end = searched + i + 1;
                if end > self.limits.max_line {
                    return Err(Error::LineTooLong {
                        limit: self.limits.max_line,
                    });
                }
                let out = avail[..end].to_vec();
                self.pos += end;
                return Ok(out);
            }
            searched = avail.len();
            // ⚠ Checked BEFORE filling, so a peer that streams bytes without a
            // terminator is stopped at the bound rather than one chunk past it.
            if searched > self.limits.max_line {
                return Err(Error::LineTooLong {
                    limit: self.limits.max_line,
                });
            }
            if !self.fill()? {
                if self.buf.len() == self.pos {
                    return Err(Error::Eof);
                }
                // A final line with no terminator. Take it; the parser will
                // decide whether it is a valid response.
                let out = self.buf[self.pos..].to_vec();
                self.pos = self.buf.len();
                return Ok(out);
            }
        }
    }

    /// Exactly `n` bytes of literal payload.
    ///
    /// ⚠ Allocates incrementally. `Vec::with_capacity(n)` on a
    /// server-controlled `n` is a memory-exhaustion primitive even when `n` is
    /// under the limit, because the bytes need never arrive.
    fn read_literal(&mut self, n: u64) -> Result<Vec<u8>> {
        if n > self.limits.max_literal {
            return Err(Error::LiteralTooLong {
                declared: n,
                limit: self.limits.max_literal,
            });
        }
        let n = n as usize;
        let mut out = Vec::new();
        while out.len() < n {
            let want = n - out.len();
            let avail = self.buf.len() - self.pos;
            if avail == 0 {
                if !self.fill()? {
                    return Err(Error::Eof);
                }
                continue;
            }
            let take = want.min(self.buf.len() - self.pos);
            out.extend_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
        }
        Ok(out)
    }

    /// One complete logical line: physical lines and literals until a physical
    /// line ends without announcing another literal.
    pub fn read_line(&mut self) -> Result<Line> {
        let mut pieces = Vec::new();
        let mut total: u64 = 0;
        loop {
            let line = self.read_physical_line()?;
            total = total.saturating_add(line.len() as u64);
            if total > self.limits.max_response {
                return Err(Error::ResponseTooLong {
                    total,
                    limit: self.limits.max_response,
                });
            }
            let declared = literal_length(&line)?;
            pieces.push(Piece::Text(line));
            let Some(n) = declared else {
                return Ok(Line { pieces });
            };
            // ⚠ ORDER MATTERS. The single-literal bound is checked first
            // because it is the more specific complaint and the one whose
            // number the caller can act on; checking the sum first reports a
            // declared length nobody declared.
            if n > self.limits.max_literal {
                return Err(Error::LiteralTooLong {
                    declared: n,
                    limit: self.limits.max_literal,
                });
            }
            // ⚠ Bound the SUM before reading, not after: `max_literal` alone
            // lets a peer send unlimited literals of legal size on one line.
            if total.saturating_add(n) > self.limits.max_response {
                return Err(Error::ResponseTooLong {
                    total: total.saturating_add(n),
                    limit: self.limits.max_response,
                });
            }
            let payload = self.read_literal(n)?;
            total = total.saturating_add(payload.len() as u64);
            pieces.push(Piece::Literal(payload));
        }
    }
}

/// `Some(n)` if this physical line ends by announcing an `{n}` literal.
///
/// ⚠ This is genuinely ambiguous in IMAP and the ambiguity is the RFC's, not
/// ours: `resp-text` is free-form and may legally end with `{5}`, in which case
/// a server that means it as text and a server that means it as a literal are
/// byte-identical. Every client resolves it the same way — trailing `{digits}`
/// is a literal — because the alternative breaks every real FETCH. Recorded
/// here so the next person to find it knows it was seen rather than missed.
fn literal_length(line: &[u8]) -> Result<Option<u64>> {
    let body = line
        .strip_suffix(b"\r\n")
        .or_else(|| line.strip_suffix(b"\n"))
        .unwrap_or(line);
    if body.last() != Some(&b'}') {
        return Ok(None);
    }
    let Some(open) = body.iter().rposition(|&b| b == b'{') else {
        return Ok(None);
    };
    let digits = &body[open + 1..body.len() - 1];
    // `{}` is not a literal; nor is `{12a}`. A server-sent literal never has
    // the LITERAL+ `+` suffix — that form is client-to-server only.
    if digits.is_empty() || !digits.iter().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    // ⚠ Overflow is a refusal, not a wrap. `{99999999999999999999}` must not
    // become a small number.
    let mut n: u64 = 0;
    for &d in digits {
        n = n
            .checked_mul(10)
            .and_then(|v| v.checked_add((d - b'0') as u64))
            .ok_or(Error::BadLiteral)?;
    }
    Ok(Some(n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn r(bytes: &[u8]) -> Reader<Cursor<Vec<u8>>> {
        Reader::new(Cursor::new(bytes.to_vec()))
    }

    #[test]
    fn a_plain_line_is_one_text_piece() {
        let line = r(b"* OK hello\r\n").read_line().unwrap();
        assert_eq!(line.pieces, vec![Piece::Text(b"* OK hello\r\n".to_vec())]);
    }

    #[test]
    fn a_literal_becomes_its_own_piece_and_the_line_continues() {
        let line = r(b"* 1 FETCH (BODY[] {5}\r\nabcde)\r\n")
            .read_line()
            .unwrap();
        assert_eq!(
            line.pieces,
            vec![
                Piece::Text(b"* 1 FETCH (BODY[] {5}\r\n".to_vec()),
                Piece::Literal(b"abcde".to_vec()),
                Piece::Text(b")\r\n".to_vec()),
            ]
        );
    }

    #[test]
    fn several_literals_on_one_logical_line() {
        // The form the Dovecot recording contains and a mock would not.
        let line = r(b"* 1 FETCH (A {2}\r\nxy B {3}\r\npqr)\r\n")
            .read_line()
            .unwrap();
        let literals: Vec<&Vec<u8>> = line
            .pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Literal(b) => Some(b),
                _ => None,
            })
            .collect();
        assert_eq!(literals, vec![&b"xy".to_vec(), &b"pqr".to_vec()]);
    }

    #[test]
    fn a_literal_containing_crlf_does_not_end_the_line() {
        let line = r(b"* 1 FETCH (BODY[] {6}\r\na\r\nb\r\n)\r\n")
            .read_line()
            .unwrap();
        assert_eq!(line.pieces.len(), 3);
        assert_eq!(line.pieces[1], Piece::Literal(b"a\r\nb\r\n".to_vec()));
    }

    #[test]
    fn bare_lf_terminates_a_line() {
        // Not leniency for its own sake: refusing would only turn a broken
        // server's response into a different error, with no safety gained.
        let line = r(b"* OK bare\n").read_line().unwrap();
        assert_eq!(line.pieces, vec![Piece::Text(b"* OK bare\n".to_vec())]);
    }

    #[test]
    fn reads_are_reassembled_across_chunk_boundaries() {
        /// A reader that yields one byte at a time, so every boundary in the
        /// buffering code is crossed.
        struct Drip(Vec<u8>, usize);
        impl std::io::Read for Drip {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.1 >= self.0.len() || out.is_empty() {
                    return Ok(0);
                }
                out[0] = self.0[self.1];
                self.1 += 1;
                Ok(1)
            }
        }
        let src = b"* 1 FETCH (BODY[] {5}\r\nabcde)\r\n".to_vec();
        let mut reader = Reader::new(Drip(src, 0));
        let line = reader.read_line().unwrap();
        assert_eq!(line.pieces[1], Piece::Literal(b"abcde".to_vec()));
    }

    #[test]
    fn the_stream_is_left_exactly_after_the_line() {
        let mut reader = r(b"* OK one\r\n* OK two\r\n");
        let _ = reader.read_line().unwrap();
        let second = reader.read_line().unwrap();
        assert_eq!(second.pieces, vec![Piece::Text(b"* OK two\r\n".to_vec())]);
    }

    #[test]
    fn literal_length_recognises_only_a_trailing_brace_group() {
        assert_eq!(literal_length(b"a {5}\r\n").unwrap(), Some(5));
        assert_eq!(literal_length(b"a {5} b\r\n").unwrap(), None);
        assert_eq!(literal_length(b"a {}\r\n").unwrap(), None);
        assert_eq!(literal_length(b"a {5a}\r\n").unwrap(), None);
        assert_eq!(literal_length(b"a 5}\r\n").unwrap(), None);
        assert_eq!(literal_length(b"a {0}\r\n").unwrap(), Some(0));
        // ⚠ Overflow is a refusal, never a wrap.
        assert!(matches!(
            literal_length(b"a {99999999999999999999999}\r\n"),
            Err(Error::BadLiteral)
        ));
    }

    #[test]
    fn eof_before_anything_is_eof() {
        assert!(matches!(r(b"").read_line(), Err(Error::Eof)));
    }
}
