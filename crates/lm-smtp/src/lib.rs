//! Submission — [04 §7](../../../docs/04-mail-engine.md#7-sending-lm-smtp).
//!
//! `compose → validate → enqueue → hold → submit → record`. **This crate is the
//! `submit` step and nothing else.** 04 §8's durable operation queue, undo-send,
//! drafts sync and the rules engine are separate slices with separate evidence.
//!
//! # ⚠ Generic over `Read`/`Write`, and that is the load-bearing decision
//!
//! [`Session`] speaks to any `R: Read` + `W: Write`. Over a `Cursor` its
//! security properties are three-line tests; over a [`lm_tls::TlsDuplex`] it is
//! the real client. `lm-imap` was built this way and its own manifest records
//! why: the parser was already known to work when the transport arrived, and
//! the transport changed none of it.
//!
//! # ⚠⚠ What this refuses to do
//!
//! - **No cleartext authentication, ever.** [`Session::authenticate`] returns
//!   [`Error::Cleartext`] unless the session was built on an encrypted
//!   transport. There is no override.
//! - **No STARTTLS downgrade.** Every failure in [`starttls_connect`] is an
//!   error; none of them yields a cleartext session.
//! - **No silent retry of a permanent rejection.** [`Error::Rejected`] carries
//!   `permanent`, because 04 §7 is explicit: *"never silently retry a 5xx; a
//!   permanent rejection retried in a loop is how users get blocked by their
//!   provider."* Classifying it is this crate's job; deciding what to do about
//!   it belongs to the queue that does not exist yet.

use std::io::{self, Read, Write};

pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong. ⚠ A rejection by the server is its own variant, separate
/// from an I/O failure, because the two need opposite responses: a socket error
/// is worth retrying and a 5xx is not.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The server said something this crate cannot parse as SMTP.
    Protocol(String),
    /// The server answered a command with a negative reply.
    ///
    /// ⚠⚠ `permanent` is the 4xx/5xx split and it is the whole reason this
    /// variant carries a code at all. 04 §7: 4xx retries with backoff, 5xx
    /// moves to a failed state and surfaces the server's text **verbatim**.
    Rejected {
        code: u16,
        text: String,
        permanent: bool,
    },
    /// No mutually-supported `AUTH` mechanism.
    NoMechanism(String),
    /// ❗ Authentication was attempted on an unencrypted transport and refused.
    Cleartext(String),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Protocol(s) => write!(f, "{s}"),
            Error::Rejected {
                code,
                text,
                permanent,
            } => write!(
                f,
                "the server rejected the command with {code} ({}): {text}",
                if *permanent { "permanent" } else { "transient" }
            ),
            Error::NoMechanism(s) => write!(f, "{s}"),
            Error::Cleartext(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for Error {}

/// How the socket underneath this session is protected.
///
/// ⚠⚠ **Passed in, never inferred, and not a bare `bool`.** `Session` is
/// generic over `Read`/`Write` precisely so it cannot see the transport — which
/// means it cannot work this out for itself, and a caller that got it wrong
/// would silently enable cleartext `AUTH`. A named enum makes the call site say
/// which one it opened instead of writing `true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// TLS from the first byte — submission on 465.
    ImplicitTls,
    /// Cleartext, and therefore **only** legal as the first half of STARTTLS.
    /// A session left in this state refuses to authenticate.
    Cleartext,
}

// ---------------------------------------------------------------------------
// Replies
// ---------------------------------------------------------------------------

/// One SMTP reply, which may have arrived as several lines.
///
/// ⚠ RFC 5321 §4.2.1: a multiline reply repeats the code on every line with a
/// `-` after it, and the last line has a space. The code is checked to be the
/// SAME on every line — a reply whose continuation lines disagree is not a
/// reply this crate will act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub code: u16,
    /// The text after the code on each line, in order. The first is the
    /// greeting for `EHLO`; the rest are keywords.
    pub lines: Vec<String>,
}

impl Reply {
    /// 2xx and 3xx. ⚠ 3xx counts: `354` is how `DATA` says "go ahead".
    pub fn is_positive(&self) -> bool {
        (200..400).contains(&self.code)
    }

    /// 5xx. See [`Error::Rejected`] for why this is worth naming.
    pub fn is_permanent(&self) -> bool {
        self.code >= 500
    }

    /// Turn a negative reply into an error, preserving the server's own text.
    pub fn rejection(&self) -> Error {
        Error::Rejected {
            code: self.code,
            text: self.lines.join(" "),
            permanent: self.is_permanent(),
        }
    }
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

/// What `EHLO` advertised.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    items: Vec<String>,
}

impl Capabilities {
    /// ⚠ The FIRST line of an `EHLO` reply is the server greeting, not a
    /// keyword. Treating it as one makes `has()` true for whatever the server
    /// chose to call itself.
    fn from_ehlo(lines: &[String]) -> Self {
        Capabilities {
            items: lines
                .iter()
                .skip(1)
                .map(|l| l.trim().to_ascii_uppercase())
                .filter(|l| !l.is_empty())
                .collect(),
        }
    }

    /// ⚠ Matches the KEYWORD, not a substring: `SIZE 35882577` has the keyword
    /// `SIZE`, and a naive `contains` would also report `AUTH` for a server
    /// advertising `NOAUTH`.
    pub fn has(&self, keyword: &str) -> bool {
        let want = keyword.to_ascii_uppercase();
        self.items
            .iter()
            .any(|i| i.as_str() == want || i.starts_with(&format!("{want} ")))
    }

    /// The mechanisms on the `AUTH` line, uppercased.
    pub fn auth_mechanisms(&self) -> Vec<String> {
        self.items
            .iter()
            .find(|i| i.as_str() == "AUTH" || i.starts_with("AUTH "))
            .map(|line| {
                line.split_whitespace()
                    .skip(1)
                    .map(|m| m.to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|s| s.as_str())
    }
}

// ---------------------------------------------------------------------------
// Reader
// ---------------------------------------------------------------------------

/// A line reader that can say how much it is holding.
///
/// ❗ [`Reader::buffered`] exists for exactly one caller —
/// [`negotiate_starttls`] — and it is the whole STARTTLS defence. See there.
struct Reader<R> {
    inner: R,
    buf: Vec<u8>,
    pos: usize,
}

impl<R: Read> Reader<R> {
    fn new(inner: R) -> Self {
        Reader {
            inner,
            buf: Vec::new(),
            pos: 0,
        }
    }

    /// Unconsumed bytes. ⚠ NOT "bytes available on the socket" — bytes this
    /// reader has already taken off it and not yet returned.
    fn buffered(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn line(&mut self) -> Result<String> {
        loop {
            if let Some(offset) = self.buf[self.pos..].iter().position(|&b| b == b'\n') {
                let end = self.pos + offset;
                let out = {
                    let mut slice = &self.buf[self.pos..end];
                    if slice.last() == Some(&b'\r') {
                        slice = &slice[..slice.len() - 1];
                    }
                    String::from_utf8_lossy(slice).into_owned()
                };
                self.pos = end + 1;
                if self.pos == self.buf.len() {
                    self.buf.clear();
                    self.pos = 0;
                }
                return Ok(out);
            }
            let mut chunk = [0u8; 4096];
            let n = self.inner.read(&mut chunk)?;
            if n == 0 {
                return Err(Error::Protocol(
                    "the connection closed in the middle of a reply".into(),
                ));
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    fn reply(&mut self) -> Result<Reply> {
        let mut lines = Vec::new();
        let mut code: Option<u16> = None;
        loop {
            let line = self.line()?;
            let bytes = line.as_bytes();
            if bytes.len() < 3 || !bytes[..3].iter().all(|b| b.is_ascii_digit()) {
                return Err(Error::Protocol(format!(
                    "reply line does not begin with a three-digit code: {line:?}"
                )));
            }
            // ⚠ Built from bytes rather than by slicing the &str: a line
            // beginning with a multi-byte character would panic on `&line[..3]`,
            // and a malformed server is exactly what this parser exists to meet.
            let this = (u16::from(bytes[0] - b'0')) * 100
                + (u16::from(bytes[1] - b'0')) * 10
                + u16::from(bytes[2] - b'0');
            match code {
                None => code = Some(this),
                Some(first) if first != this => {
                    return Err(Error::Protocol(format!(
                        "a multiline reply changed code from {first} to {this}"
                    )))
                }
                Some(_) => {}
            }
            lines.push(line.get(4..).unwrap_or("").to_string());
            match bytes.get(3) {
                Some(b'-') => continue,
                Some(b' ') | None => break,
                Some(other) => {
                    return Err(Error::Protocol(format!(
                        "reply line has {:?} after its code, expected a space or a hyphen",
                        *other as char
                    )))
                }
            }
        }
        Ok(Reply {
            code: code.unwrap_or(0),
            lines,
        })
    }
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/// One submission conversation.
pub struct Session<R, W> {
    reader: Reader<R>,
    writer: W,
    caps: Capabilities,
    encrypted: bool,
    ehlo_name: String,
}

impl<R: Read, W: Write> Session<R, W> {
    /// Read the `220` greeting, then `EHLO`.
    ///
    /// ⚠ `ehlo_name` is what this client calls itself. RFC 5321 §4.1.4 wants a
    /// fully-qualified domain or an address literal in brackets; a caller with
    /// neither should pass `[127.0.0.1]` rather than invent a hostname.
    pub fn connect(read: R, write: W, transport: Transport, ehlo_name: &str) -> Result<Self> {
        let mut s = Session {
            reader: Reader::new(read),
            writer: write,
            caps: Capabilities::default(),
            encrypted: transport == Transport::ImplicitTls,
            ehlo_name: ehlo_name.to_string(),
        };
        let greeting = s.reader.reply()?;
        if greeting.code != 220 {
            return Err(greeting.rejection());
        }
        s.ehlo()?;
        Ok(s)
    }

    /// Build a session on a socket that has ALREADY completed STARTTLS.
    ///
    /// ⚠⚠ **Reads no greeting, and that is the protocol rather than an
    /// optimisation.** A server does not re-issue its `220` after STARTTLS, so
    /// a session built here with [`Session::connect`] would block waiting for a
    /// line that will never arrive, until the read timeout — which reads as a
    /// hung server. `lm_imap::Session::after_starttls` records the identical
    /// trap for IMAP.
    ///
    /// ❗ **The `EHLO` re-issue is MANDATORY and is why this exists.** RFC 3207
    /// §4.2: the client MUST discard any knowledge obtained from the server
    /// before the handshake. That list arrived in cleartext and is
    /// attacker-choosable — it is the same discipline, in a different verb, as
    /// the IMAP capability re-read.
    pub fn after_starttls(read: R, write: W, ehlo_name: &str) -> Result<Self> {
        let mut s = Session {
            reader: Reader::new(read),
            writer: write,
            // ⚠ Starts EMPTY. Nothing from before the handshake survives into
            // this session, because nothing is carried across — the old session
            // is dropped by the caller and this one begins with no knowledge.
            caps: Capabilities::default(),
            encrypted: true,
            ehlo_name: ehlo_name.to_string(),
        };
        s.ehlo()?;
        Ok(s)
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    /// Whether the transport underneath is encrypted. See [`Transport`].
    pub fn encrypted(&self) -> bool {
        self.encrypted
    }

    /// Unconsumed bytes in the reader. See [`negotiate_starttls`].
    pub fn buffered(&self) -> usize {
        self.reader.buffered()
    }

    /// Send one command line and read its reply. ⚠ Does NOT judge the reply:
    /// `DATA` answers 354 and `negotiate_starttls` wants 220, so the caller
    /// decides what counts.
    pub fn command(&mut self, line: &str) -> Result<Reply> {
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\r\n")?;
        self.writer.flush()?;
        self.reader.reply()
    }

    /// `EHLO`, replacing the capability list with what came back.
    pub fn ehlo(&mut self) -> Result<&Capabilities> {
        // ⚠ Cloned so the command borrow does not overlap the field it reads.
        let name = self.ehlo_name.clone();
        let reply = self.command(&format!("EHLO {name}"))?;
        if !reply.is_positive() {
            return Err(reply.rejection());
        }
        self.caps = Capabilities::from_ehlo(&reply.lines);
        Ok(&self.caps)
    }

    /// Authenticate, choosing a mechanism from what the server advertised.
    ///
    /// ❗❗ **REFUSES ON AN UNENCRYPTED TRANSPORT, with no override.** 04 §7's
    /// preference order is `XOAUTH2 > PLAIN (over TLS) > LOGIN > CRAM-MD5`, and
    /// the parenthesis is the point: `PLAIN` and `LOGIN` put the password on
    /// the wire in base64, which is not encryption. A client that sends them in
    /// cleartext because the server offered them has leaked the credential.
    ///
    /// ⚠ `CRAM-MD5` is deliberately NOT implemented in this slice: it is last
    /// in that order, no modern provider prefers it, and it would land an HMAC
    /// dependency to authenticate against a mechanism nothing chooses.
    pub fn authenticate(&mut self, credential: &Credential<'_>) -> Result<()> {
        if !self.encrypted {
            return Err(Error::Cleartext(
                "refusing to authenticate on an unencrypted connection: AUTH PLAIN and \
                 AUTH LOGIN are base64, not encryption, and this would put the credential \
                 on the wire in the clear"
                    .into(),
            ));
        }
        let mechanisms = self.caps.auth_mechanisms();
        let offers = |m: &str| mechanisms.iter().any(|a| a == m);

        match *credential {
            Credential::OAuth { user, access_token } => {
                if !offers("XOAUTH2") {
                    return Err(Error::NoMechanism(format!(
                        "this account signs in with OAuth but the server offers only [{}]",
                        mechanisms.join(", ")
                    )));
                }
                let initial = lm_sasl::xoauth2(user, access_token);
                let reply = self.command(&format!("AUTH XOAUTH2 {initial}"))?;
                self.finish_auth(reply)
            }
            Credential::Password { user, password } => {
                if offers("PLAIN") {
                    let mut raw = Vec::new();
                    raw.push(0u8);
                    raw.extend_from_slice(user.as_bytes());
                    raw.push(0u8);
                    raw.extend_from_slice(password.as_bytes());
                    let initial = lm_sasl::encode(&raw);
                    let reply = self.command(&format!("AUTH PLAIN {initial}"))?;
                    self.finish_auth(reply)
                } else if offers("LOGIN") {
                    let reply = self.command("AUTH LOGIN")?;
                    if reply.code != 334 {
                        return Err(reply.rejection());
                    }
                    let reply = self.command(&lm_sasl::encode(user.as_bytes()))?;
                    if reply.code != 334 {
                        return Err(reply.rejection());
                    }
                    let reply = self.command(&lm_sasl::encode(password.as_bytes()))?;
                    self.finish_auth(reply)
                } else {
                    Err(Error::NoMechanism(format!(
                        "the server offers no password mechanism this client implements: [{}]",
                        mechanisms.join(", ")
                    )))
                }
            }
        }
    }

    /// ⚠⚠ A `334` HERE IS A FAILURE, NOT A PROMPT, and answering it correctly
    /// matters. `XOAUTH2` reports errors by sending a `334` with a base64 JSON
    /// body and waiting for an empty line before it will issue the real
    /// rejection. A client that hangs up instead leaves the connection in a
    /// state the server logs as a protocol error rather than a failed login —
    /// so the user sees "the server is broken" instead of "wrong credential".
    fn finish_auth(&mut self, reply: Reply) -> Result<()> {
        let reply = if reply.code == 334 {
            self.command("")?
        } else {
            reply
        };
        if reply.code == 235 {
            return Ok(());
        }
        Err(reply.rejection())
    }

    /// `MAIL FROM` / `RCPT TO` / `DATA` for one message.
    ///
    /// ⚠ The message is sent as given. Generating RFC 5322-conformant headers —
    /// `Message-ID`, `Date`, `References`, `In-Reply-To` — is FR-3.1's other
    /// half and belongs to the composer, not to the wire.
    pub fn send(&mut self, from: &str, to: &[&str], message: &[u8]) -> Result<()> {
        if to.is_empty() {
            return Err(Error::Protocol(
                "refusing to submit a message with no recipients".into(),
            ));
        }
        let mut mail = format!("MAIL FROM:<{from}>");
        if self.caps.has("8BITMIME") {
            mail.push_str(" BODY=8BITMIME");
        }
        // ⚠ Asked for only when an address actually needs it. Announcing
        // SMTPUTF8 for an all-ASCII envelope is a claim about the message that
        // is not true, and some servers size their handling on it.
        let needs_utf8 = !from.is_ascii() || to.iter().any(|r| !r.is_ascii());
        if needs_utf8 {
            if !self.caps.has("SMTPUTF8") {
                return Err(Error::Protocol(format!(
                    "an address needs SMTPUTF8 and the server does not advertise it: \
                     from {from:?}"
                )));
            }
            mail.push_str(" SMTPUTF8");
        }
        let reply = self.command(&mail)?;
        if !reply.is_positive() {
            return Err(reply.rejection());
        }
        for recipient in to {
            let reply = self.command(&format!("RCPT TO:<{recipient}>"))?;
            if !reply.is_positive() {
                return Err(reply.rejection());
            }
        }
        let reply = self.command("DATA")?;
        if reply.code != 354 {
            return Err(reply.rejection());
        }
        self.write_body(message)?;
        let reply = self.reader.reply()?;
        if !reply.is_positive() {
            return Err(reply.rejection());
        }
        Ok(())
    }

    /// ❗ DOT-STUFFING, RFC 5321 §4.5.2. A body line beginning with `.` must be
    /// sent with the dot doubled, or the server reads it as the end of the
    /// message — and the rest of the mail becomes commands. Getting this wrong
    /// truncates messages silently and is not visible in any local test that
    /// does not contain such a line, which is why one of the tests below does.
    fn write_body(&mut self, message: &[u8]) -> Result<()> {
        let mut out = Vec::with_capacity(message.len() + 16);
        let mut at_line_start = true;
        for &b in message {
            if at_line_start && b == b'.' {
                out.push(b'.');
            }
            out.push(b);
            at_line_start = b == b'\n';
        }
        // ⚠ The terminator is `CRLF.CRLF`, so a body not already ending in CRLF
        // needs one first — otherwise the dot lands mid-line and terminates
        // nothing.
        if !out.ends_with(b"\r\n") {
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b".\r\n");
        self.writer.write_all(&out)?;
        self.writer.flush()?;
        Ok(())
    }

    /// Best-effort `QUIT`. ⚠ Errors are dropped: the connection is being
    /// discarded either way, and a failure here would mask the real outcome of
    /// whatever the caller was doing.
    pub fn quit(&mut self) {
        let _ = self.command("QUIT");
    }
}

/// What to authenticate with.
#[derive(Debug, Clone, Copy)]
pub enum Credential<'a> {
    Password {
        user: &'a str,
        password: &'a str,
    },
    OAuth {
        user: &'a str,
        access_token: &'a str,
    },
}

// ---------------------------------------------------------------------------
// STARTTLS
// ---------------------------------------------------------------------------

/// Negotiate STARTTLS on an established cleartext session.
///
/// ⚠⚠ **SEPARATE FROM [`starttls_connect`] SO IT CAN BE TESTED AT ALL.** The two
/// properties here — refusing a server that does not advertise the extension,
/// and refusing one that pipelines bytes before the handshake — cannot be
/// exercised through `starttls_connect`, which needs a real `TcpStream` and a
/// real TLS peer. Over a `Cursor` they are three-line tests. **A property that
/// is awkward to test is a property that stops being tested**, which is the
/// lesson `lm_imap::negotiate_starttls` was extracted to learn.
pub fn negotiate_starttls<R: Read, W: Write>(
    plain: &mut Session<R, W>,
    host: &str,
    port: u16,
) -> std::result::Result<(), lm_tls::ConnectError> {
    use lm_tls::ConnectError;

    // ⚠ The command is never sent hopefully. A server that does not advertise
    // the extension is told nothing about what we wanted.
    if !plain.capabilities().has("STARTTLS") {
        return Err(ConnectError::StartTls(format!(
            "{host}:{port} does not advertise STARTTLS, so this connection can never reach TLS"
        )));
    }

    let reply = plain
        .command("STARTTLS")
        .map_err(|e| ConnectError::StartTls(format!("the server refused STARTTLS: {e}")))?;
    if reply.code != 220 {
        return Err(ConnectError::StartTls(format!(
            "the server answered {} to STARTTLS: {}",
            reply.code,
            reply.lines.join(" ")
        )));
    }

    // ❗❗ THE ASSERTION THE WHOLE SEQUENCE EXISTS FOR.
    // Bytes sitting here arrived in CLEARTEXT and were chosen by whoever is on
    // the wire. Draining them would execute an attacker's script under the
    // authority of the session that is about to be encrypted.
    let pipelined = plain.buffered();
    if pipelined != 0 {
        return Err(ConnectError::StartTls(format!(
            "the server sent {pipelined} byte(s) between its STARTTLS 220 and the handshake; \
             those bytes are unauthenticated cleartext and this connection is refused \
             rather than drained"
        )));
    }
    Ok(())
}

/// Connect in cleartext and negotiate STARTTLS, returning a TLS stream.
///
/// # ⚠⚠ What makes this safe, in order
///
/// 1. The egress policy is asked first, inside [`lm_tls::connect_plaintext`] —
///    there is no second entry point that skips it.
/// 2. The server must ADVERTISE `STARTTLS`.
/// 3. ❗ **The reader must hold zero unconsumed bytes at the handshake.**
/// 4. The capability list from before the handshake is discarded entirely —
///    see [`Session::after_starttls`], which the caller must use.
/// 5. ⚠ **There is no downgrade.** Every failure returns an error; none of them
///    returns a cleartext session.
pub fn starttls_connect(
    policy: &lm_policy::EgressPolicy,
    host: &str,
    port: u16,
    config: std::sync::Arc<rustls::ClientConfig>,
    timeout: std::time::Duration,
    ehlo_name: &str,
) -> std::result::Result<lm_tls::TlsStream, lm_tls::ConnectError> {
    use lm_tls::ConnectError;

    let sock = lm_tls::connect_plaintext(policy, host, port, timeout)?;
    // ⚠ Two clones for the read and write halves, and the ORIGINAL is kept so
    // the upgrade has a socket to wrap. Dropping the clones closes only those
    // descriptors; the connection lives as long as `sock`.
    let read = sock.try_clone()?;
    let write = sock.try_clone()?;

    let mut plain = Session::connect(read, write, Transport::Cleartext, ehlo_name)
        .map_err(|e| ConnectError::StartTls(format!("before STARTTLS: {e}")))?;

    negotiate_starttls(&mut plain, host, port)?;

    // ⚠ Dropped BEFORE the upgrade. The cleartext session owns the two cloned
    // descriptors and its capability list; neither may survive into the
    // encrypted half.
    drop(plain);

    lm_tls::upgrade(sock, host, config)
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Cursor;
    use std::rc::Rc;

    /// Captures what the client wrote, so a test can assert on the WIRE rather
    /// than only on the return value. ⚠ Several of the properties below are
    /// about what must NOT be sent, and those are invisible from a `Result`.
    #[derive(Clone, Default)]
    struct Recorder(Rc<RefCell<Vec<u8>>>);

    impl Write for Recorder {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Recorder {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.borrow()).into_owned()
        }
    }

    const GREETING: &str = "220 mail.example.test ESMTP ready\r\n";
    const EHLO_FULL: &str = "250-mail.example.test\r\n\
                             250-SIZE 35882577\r\n\
                             250-8BITMIME\r\n\
                             250-STARTTLS\r\n\
                             250 AUTH PLAIN LOGIN XOAUTH2\r\n";

    fn session(script: &str) -> (Session<Cursor<Vec<u8>>, Recorder>, Recorder) {
        let w = Recorder::default();
        let s = Session::connect(
            Cursor::new(script.as_bytes().to_vec()),
            w.clone(),
            Transport::ImplicitTls,
            "[127.0.0.1]",
        )
        .expect("session");
        (s, w)
    }

    #[test]
    fn a_multiline_reply_is_one_reply_and_the_greeting_is_not_a_capability() {
        let (s, _w) = session(&format!("{GREETING}{EHLO_FULL}"));
        assert!(s.capabilities().has("STARTTLS"));
        assert!(s.capabilities().has("8BITMIME"));
        // ⚠ `SIZE 35882577` is the keyword SIZE, not the whole line.
        assert!(s.capabilities().has("SIZE"));
        // ❗ The server named itself `mail.example.test` on the FIRST line, and
        // that line is the greeting. A parser that treated it as a keyword
        // would answer true here.
        assert!(!s.capabilities().has("mail.example.test"));
        assert_eq!(
            s.capabilities().auth_mechanisms(),
            vec!["PLAIN", "LOGIN", "XOAUTH2"]
        );
    }

    #[test]
    fn a_reply_whose_continuation_changes_code_is_refused() {
        let w = Recorder::default();
        let bad = format!("{GREETING}250-one\r\n502 two\r\n");
        // ⚠ Matched rather than formatted: the Ok side is a `Session`, which is
        // generic over R and W and therefore cannot derive `Debug` — deriving it
        // would demand `Debug` from every transport, including `TlsStream`.
        match Session::connect(
            Cursor::new(bad.into_bytes()),
            w,
            Transport::ImplicitTls,
            "[127.0.0.1]",
        ) {
            Err(Error::Protocol(_)) => {}
            Err(other) => panic!("refused, but with the wrong error: {other:?}"),
            Ok(_) => panic!("a reply whose continuation changed code was accepted"),
        }
    }

    /// ❗❗ 04 §7: *"never silently retry a 5xx"*. The split has to be available
    /// to the caller, which means it has to be on the error.
    #[test]
    fn a_4xx_is_transient_and_a_5xx_is_permanent() {
        for (code, permanent) in [(421u16, false), (450, false), (500, true), (550, true)] {
            let reply = Reply {
                code,
                lines: vec!["nope".into()],
            };
            match reply.rejection() {
                Error::Rejected { permanent: p, .. } => assert_eq!(p, permanent, "code {code}"),
                other => panic!("{code} produced {other:?}"),
            }
        }
    }

    /// ❗❗ THE STARTTLS ATTACK CLASS. Bytes between the `220` and the handshake
    /// arrived in cleartext and were chosen by whoever is on the wire.
    #[test]
    fn a_server_that_pipelines_before_the_handshake_is_refused_not_drained() {
        let script =
            format!("{GREETING}{EHLO_FULL}220 go ahead\r\n250-injected\r\n250 by an attacker\r\n");
        let (mut s, _w) = session(&script);
        let r = negotiate_starttls(&mut s, "mail.example.test", 587);
        match r {
            Err(lm_tls::ConnectError::StartTls(m)) => {
                assert!(m.contains("refused"), "{m}");
                assert!(m.contains("rather than drained"), "{m}");
            }
            other => panic!("pipelining was not refused: {other:?}"),
        }
    }

    /// ⚠ The command is never sent hopefully — and the RECORDER is what proves
    /// it, because "we did not send STARTTLS" is invisible from the error.
    #[test]
    fn starttls_is_not_even_attempted_when_it_is_not_advertised() {
        let no_tls = "250-mail.example.test\r\n250 AUTH PLAIN\r\n";
        let (mut s, w) = session(&format!("{GREETING}{no_tls}"));
        let r = negotiate_starttls(&mut s, "mail.example.test", 587);
        assert!(matches!(r, Err(lm_tls::ConnectError::StartTls(_))), "{r:?}");
        assert!(
            !w.text().contains("STARTTLS"),
            "the command was sent to a server that never offered it: {}",
            w.text()
        );
    }

    /// ⚠⚠ `after_starttls` reads NO greeting. If it did, this script — which has
    /// only an EHLO reply in it — would be consumed as the greeting and the
    /// session would then block on a line that never comes.
    #[test]
    fn after_starttls_re_issues_ehlo_and_starts_from_an_empty_capability_list() {
        let after = "250-mail.example.test\r\n250 AUTH XOAUTH2\r\n";
        let w = Recorder::default();
        let s = Session::after_starttls(
            Cursor::new(after.as_bytes().to_vec()),
            w.clone(),
            "[127.0.0.1]",
        )
        .expect("session after starttls");
        assert!(
            w.text().starts_with("EHLO "),
            "no EHLO was sent: {}",
            w.text()
        );
        // ❗ RFC 3207 §4.2: everything learned before the handshake is
        // discarded. The cleartext list above advertised PLAIN, LOGIN and
        // STARTTLS; this one advertises neither PLAIN nor STARTTLS, so a
        // session that carried anything over would answer true here.
        assert_eq!(s.capabilities().auth_mechanisms(), vec!["XOAUTH2"]);
        assert!(!s.capabilities().has("STARTTLS"));
        assert!(!s.capabilities().has("SIZE"));
        assert!(s.encrypted());
    }

    /// ❗❗ PLAIN and LOGIN are base64, not encryption.
    #[test]
    fn authentication_is_refused_on_a_cleartext_transport() {
        let w = Recorder::default();
        let mut s = Session::connect(
            Cursor::new(format!("{GREETING}{EHLO_FULL}").into_bytes()),
            w.clone(),
            Transport::Cleartext,
            "[127.0.0.1]",
        )
        .expect("session");
        let r = s.authenticate(&Credential::Password {
            user: "someone@example.test",
            password: "hunter2",
        });
        assert!(matches!(r, Err(Error::Cleartext(_))), "{r:?}");
        // ⚠ THE ROW THAT MATTERS: not merely that it returned an error, but
        // that the credential never reached the wire.
        let wire = w.text();
        assert!(!wire.contains("AUTH"), "an AUTH command was sent: {wire}");
        assert!(!wire.contains("hunter2"), "the password reached the wire");
    }

    #[test]
    fn plain_is_preferred_over_login_and_carries_the_credential_correctly() {
        let script = format!("{GREETING}{EHLO_FULL}235 authenticated\r\n");
        let (mut s, w) = session(&script);
        s.authenticate(&Credential::Password {
            user: "someone@example.test",
            password: "hunter2",
        })
        .expect("auth");
        let wire = w.text();
        assert!(wire.contains("AUTH PLAIN "), "{wire}");
        assert!(
            !wire.contains("AUTH LOGIN"),
            "LOGIN was used despite PLAIN: {wire}"
        );
        // NUL user NUL password, base64. Decoded by eye rather than by a
        // decoder this crate does not have.
        let expected = lm_sasl::encode(b"\0someone@example.test\0hunter2");
        assert!(wire.contains(&expected), "{wire}");
    }

    #[test]
    fn login_is_used_only_when_plain_is_absent() {
        let only_login = "250-mail.example.test\r\n250 AUTH LOGIN\r\n";
        let script =
            format!("{GREETING}{only_login}334 VXNlcm5hbWU6\r\n334 UGFzc3dvcmQ6\r\n235 ok\r\n");
        let (mut s, w) = session(&script);
        s.authenticate(&Credential::Password {
            user: "u",
            password: "p",
        })
        .expect("auth");
        let wire = w.text();
        assert!(wire.contains("AUTH LOGIN"), "{wire}");
        assert!(wire.contains(&lm_sasl::encode(b"u")), "{wire}");
        assert!(wire.contains(&lm_sasl::encode(b"p")), "{wire}");
    }

    /// ⚠ An OAuth account must not silently fall back to a password mechanism —
    /// there is no password to fall back to, and trying one would send an empty
    /// credential.
    #[test]
    fn an_oauth_credential_refuses_a_server_without_xoauth2() {
        let no_oauth = "250-mail.example.test\r\n250 AUTH PLAIN LOGIN\r\n";
        let (mut s, w) = session(&format!("{GREETING}{no_oauth}"));
        let r = s.authenticate(&Credential::OAuth {
            user: "someone@example.test",
            access_token: "ya29.token",
        });
        assert!(matches!(r, Err(Error::NoMechanism(_))), "{r:?}");
        assert!(
            !w.text().contains("ya29.token"),
            "the token reached the wire"
        );
    }

    /// ⚠⚠ A `334` after XOAUTH2 is a FAILURE carrying a base64 body, and the
    /// server wants an empty line before it will issue the real rejection.
    #[test]
    fn an_xoauth2_challenge_is_answered_with_an_empty_line_then_reported() {
        let script = format!(
            "{GREETING}{EHLO_FULL}334 eyJzdGF0dXMiOiI0MDEifQ==\r\n535 5.7.8 bad credentials\r\n"
        );
        let (mut s, w) = session(&script);
        let r = s.authenticate(&Credential::OAuth {
            user: "someone@example.test",
            access_token: "expired",
        });
        match r {
            Err(Error::Rejected {
                code, permanent, ..
            }) => {
                assert_eq!(code, 535);
                assert!(permanent);
            }
            other => panic!("{other:?}"),
        }
        // The empty line the protocol requires, between the challenge and the
        // rejection.
        assert!(
            w.text().contains("\r\n\r\n"),
            "no empty line was sent: {:?}",
            w.text()
        );
    }

    /// ❗ RFC 5321 §4.5.2. Without this a body line beginning with `.` ends the
    /// message early and the rest of the mail is read as COMMANDS.
    #[test]
    fn a_body_line_beginning_with_a_dot_is_stuffed() {
        let script = format!("{GREETING}{EHLO_FULL}250 ok\r\n250 ok\r\n354 go\r\n250 queued\r\n");
        let (mut s, w) = session(&script);
        s.send(
            "a@example.test",
            &["b@example.test"],
            b"Subject: t\r\n\r\nfirst\r\n.hidden\r\nlast\r\n",
        )
        .expect("send");
        let wire = w.text();
        assert!(
            wire.contains("\r\n..hidden\r\n"),
            "the dot was not stuffed: {wire:?}"
        );
        assert!(wire.ends_with("\r\n.\r\n"), "bad terminator: {wire:?}");
        // ⚠ The CONTROL: an ordinary line must not gain a dot.
        assert!(wire.contains("\r\nfirst\r\n"), "{wire:?}");
    }

    #[test]
    fn a_body_not_ending_in_crlf_still_terminates_correctly() {
        let script = format!("{GREETING}{EHLO_FULL}250 ok\r\n250 ok\r\n354 go\r\n250 queued\r\n");
        let (mut s, w) = session(&script);
        s.send(
            "a@example.test",
            &["b@example.test"],
            b"no trailing newline",
        )
        .expect("send");
        assert!(
            w.text().ends_with("no trailing newline\r\n.\r\n"),
            "{:?}",
            w.text()
        );
    }

    #[test]
    fn eight_bit_mime_is_announced_when_offered_and_a_rejected_recipient_is_reported() {
        let script = format!("{GREETING}{EHLO_FULL}250 ok\r\n550 5.1.1 no such user\r\n");
        let (mut s, w) = session(&script);
        let r = s.send("a@example.test", &["ghost@example.test"], b"x\r\n");
        match r {
            Err(Error::Rejected {
                code,
                permanent,
                text,
            }) => {
                assert_eq!(code, 550);
                assert!(permanent);
                // ⚠ VERBATIM, as 04 §7 requires — the user is shown what the
                // server said, not a paraphrase.
                assert!(text.contains("no such user"), "{text}");
            }
            other => panic!("{other:?}"),
        }
        assert!(
            w.text()
                .contains("MAIL FROM:<a@example.test> BODY=8BITMIME"),
            "{}",
            w.text()
        );
    }

    #[test]
    fn an_address_needing_smtputf8_is_refused_when_the_server_cannot_do_it() {
        let (mut s, _w) = session(&format!("{GREETING}{EHLO_FULL}"));
        let r = s.send("sender@例え.test", &["b@example.test"], b"x\r\n");
        assert!(matches!(r, Err(Error::Protocol(_))), "{r:?}");
    }

    #[test]
    fn submitting_with_no_recipients_is_refused_before_anything_is_sent() {
        let (mut s, w) = session(&format!("{GREETING}{EHLO_FULL}"));
        let before = w.text().len();
        let r = s.send("a@example.test", &[], b"x\r\n");
        assert!(matches!(r, Err(Error::Protocol(_))), "{r:?}");
        assert_eq!(w.text().len(), before, "something was sent anyway");
    }
}
