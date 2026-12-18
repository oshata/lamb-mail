//! Recording a conversation, and replaying it — [12 §3.1](../../../docs/12-testing-quality.md).
//!
//! # What each half is worth, stated so neither is mistaken for the other
//!
//! 12 §3.1 asks for recorded dialogues *"replayed against the client with
//! byte-exact expectations"*. That is two claims and they have different
//! strengths:
//!
//! - **The server's bytes are real.** They came out of a Dovecot. Nobody chose
//!   them, which is why the recording contains forms nobody would have written
//!   into a mock — a literal followed by more of the same response line, a
//!   partial fetch echoing only its origin octet.
//! - **The client's bytes are a golden file.** They came out of *this* client
//!   at a moment when a live server accepted them. Asserting them catches a
//!   change in what we send; it does not independently validate it.
//!
//! ⚠ Calling the second half "verification" would be circular. What validates
//! the commands is `packaging/imap-live.sh`, where a real server either accepts
//! the conversation or does not. The replay is the **regression test** that
//! stops the conversation changing unnoticed between live runs — which matters
//! precisely because the live run needs a container and the replay does not.
//!
//! # The format
//!
//! Identical to `packaging/record_dovecot.py`'s, and deliberately so: one
//! reader, one writer, two producers. Every physical line of the byte stream
//! carries a three-byte direction prefix; strip three bytes from each line and
//! concatenate to recover the stream exactly. A lower-case prefix marks a run
//! that ended mid-line, whose trailing newline in the file is padding.

use std::io::{Read, Result as IoResult, Write};
use std::sync::{Arc, Mutex};

/// One direction-tagged run of bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// `b'C'` for client-to-server, `b'S'` for server-to-client.
    pub direction: u8,
    pub bytes: Vec<u8>,
}

/// The bytes of a conversation, in order.
#[derive(Debug, Clone, Default)]
pub struct Transcript {
    pub runs: Vec<Run>,
}

impl Transcript {
    pub fn push(&mut self, direction: u8, bytes: &[u8]) {
        match self.runs.last_mut() {
            Some(last) if last.direction == direction => last.bytes.extend_from_slice(bytes),
            _ => self.runs.push(Run {
                direction,
                bytes: bytes.to_vec(),
            }),
        }
    }

    /// Everything the server said, concatenated.
    pub fn server_bytes(&self) -> Vec<u8> {
        self.runs
            .iter()
            .filter(|r| r.direction == b'S')
            .flat_map(|r| r.bytes.clone())
            .collect()
    }

    /// Render to the committed format.
    pub fn render(&self, header: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for line in header.lines() {
            out.extend_from_slice(b"# ");
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
        }
        for run in &self.runs {
            for piece in run.bytes.split_inclusive(|&b| b == b'\n') {
                if piece.ends_with(b"\n") {
                    out.push(run.direction);
                } else {
                    out.push(run.direction.to_ascii_lowercase());
                }
                out.extend_from_slice(b": ");
                out.extend_from_slice(piece);
                if !piece.ends_with(b"\n") {
                    out.push(b'\n');
                }
            }
        }
        out
    }

    /// Read the committed format back.
    pub fn parse(body: &[u8]) -> Transcript {
        let mut t = Transcript::default();
        for line in body.split_inclusive(|&b| b == b'\n') {
            if line.starts_with(b"#") || line.len() < 3 {
                continue;
            }
            let tag = line[0];
            let payload = &line[3..];
            let (direction, bytes) = if tag.is_ascii_lowercase() {
                (
                    tag.to_ascii_uppercase(),
                    payload.strip_suffix(b"\n").unwrap_or(payload),
                )
            } else {
                (tag, payload)
            };
            if direction != b'C' && direction != b'S' {
                continue;
            }
            t.push(direction, bytes);
        }
        t
    }
}

/// A `Read`/`Write` pair that tees everything into a [`Transcript`].
///
/// Wraps whatever the caller already has, so recording a live session costs one
/// line at the call site and nothing anywhere else.
pub struct Recorder<S> {
    inner: S,
    direction: u8,
    log: Arc<Mutex<Transcript>>,
}

impl<S> Recorder<S> {
    /// `direction` is what THIS half writes into the log: `b'S'` for the read
    /// half (bytes arriving from the server), `b'C'` for the write half.
    pub fn new(inner: S, direction: u8, log: Arc<Mutex<Transcript>>) -> Self {
        Recorder {
            inner,
            direction,
            log,
        }
    }
}

impl<S: Read> Read for Recorder<S> {
    fn read(&mut self, out: &mut [u8]) -> IoResult<usize> {
        let n = self.inner.read(out)?;
        if n > 0 {
            if let Ok(mut log) = self.log.lock() {
                log.push(self.direction, &out[..n]);
            }
        }
        Ok(n)
    }
}

impl<S: Write> Write for Recorder<S> {
    fn write(&mut self, buf: &[u8]) -> IoResult<usize> {
        let n = self.inner.write(buf)?;
        if let Ok(mut log) = self.log.lock() {
            log.push(self.direction, &buf[..n]);
        }
        Ok(n)
    }
    fn flush(&mut self) -> IoResult<()> {
        self.inner.flush()
    }
}

// ---------------------------------------------------------------------------
// Replay
// ---------------------------------------------------------------------------

/// What went wrong during a replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Divergence {
    /// The client sent bytes the recording does not have at this point.
    ///
    /// ⚠ The interesting failure. It means the conversation changed, which is
    /// either a regression or a deliberate change that needs a re-record and a
    /// live run to confirm the new commands are still accepted.
    Command {
        at: usize,
        expected: String,
        got: String,
    },
    /// The client asked for more server bytes than the recording holds.
    ServerExhausted { at: usize },
    /// The recording still had server bytes when the client stopped.
    Unconsumed { remaining: usize },
}

impl std::fmt::Display for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Divergence::Command { at, expected, got } => write!(
                f,
                "at byte {at} the client sent {got:?} but the recording has {expected:?}"
            ),
            Divergence::ServerExhausted { at } => {
                write!(
                    f,
                    "the client kept reading past the end of the recording (byte {at})"
                )
            }
            Divergence::Unconsumed { remaining } => {
                write!(
                    f,
                    "{remaining} bytes of recorded server responses were never read"
                )
            }
        }
    }
}

struct ReplayState {
    runs: Vec<Run>,
    /// Index into `runs`.
    at: usize,
    /// Offset within `runs[at]`.
    off: usize,
    diverged: Option<Divergence>,
    consumed_client: usize,
}

/// A server that answers from a recording and requires the client to say what
/// the recording says it said.
///
/// Clone the pair out with [`ReplayServer::split`].
pub struct ReplayServer {
    state: Arc<Mutex<ReplayState>>,
}

/// The read half handed to the client.
pub struct ReplayRead(Arc<Mutex<ReplayState>>);
/// The write half handed to the client.
pub struct ReplayWrite(Arc<Mutex<ReplayState>>);

impl ReplayServer {
    pub fn new(t: &Transcript) -> Self {
        ReplayServer {
            state: Arc::new(Mutex::new(ReplayState {
                runs: t.runs.clone(),
                at: 0,
                off: 0,
                diverged: None,
                consumed_client: 0,
            })),
        }
    }

    pub fn split(&self) -> (ReplayRead, ReplayWrite) {
        (
            ReplayRead(Arc::clone(&self.state)),
            ReplayWrite(Arc::clone(&self.state)),
        )
    }

    /// The first divergence, or `None` if the client matched the recording.
    ///
    /// ⚠ Also reports **unconsumed** server bytes. Without that a client that
    /// stops early — after one command instead of ten — replays "successfully"
    /// against a ten-command recording, which is the vacuous pass this whole
    /// mechanism exists to avoid.
    pub fn divergence(&self) -> Option<Divergence> {
        let s = self.state.lock().expect("replay lock");
        if let Some(d) = &s.diverged {
            return Some(d.clone());
        }
        let remaining: usize = s
            .runs
            .iter()
            .skip(s.at)
            .enumerate()
            .filter(|(i, r)| r.direction == b'S' && (*i > 0 || s.off < r.bytes.len()))
            .map(|(i, r)| {
                if i == 0 {
                    r.bytes.len() - s.off
                } else {
                    r.bytes.len()
                }
            })
            .sum();
        if remaining > 0 {
            return Some(Divergence::Unconsumed { remaining });
        }
        None
    }

    /// Bytes of client commands matched so far — for tests that want to assert
    /// the replay really ran rather than trusting an absent divergence.
    pub fn client_bytes_matched(&self) -> usize {
        self.state.lock().expect("replay lock").consumed_client
    }
}

impl ReplayState {
    /// Advance past any fully consumed runs.
    fn settle(&mut self) {
        while self.at < self.runs.len() && self.off >= self.runs[self.at].bytes.len() {
            self.at += 1;
            self.off = 0;
        }
    }
}

impl Read for ReplayRead {
    fn read(&mut self, out: &mut [u8]) -> IoResult<usize> {
        let mut s = self.0.lock().expect("replay lock");
        s.settle();
        // ⚠ Skip client runs the client never sent. That happens when the
        // client legitimately batches differently; the command CONTENT is what
        // is asserted, in the write half, not the chunking.
        if s.at >= s.runs.len() {
            return Ok(0);
        }
        if s.runs[s.at].direction != b'S' {
            // The recording expects the client to speak next. Returning EOF
            // here would look like a closed connection; returning 0 is right
            // and the client will write.
            return Ok(0);
        }
        let run = &s.runs[s.at];
        let n = (run.bytes.len() - s.off).min(out.len());
        out[..n].copy_from_slice(&run.bytes[s.off..s.off + n]);
        s.off += n;
        Ok(n)
    }
}

impl Write for ReplayWrite {
    fn write(&mut self, buf: &[u8]) -> IoResult<usize> {
        let mut s = self.0.lock().expect("replay lock");
        if s.diverged.is_some() {
            return Ok(buf.len());
        }
        s.settle();
        if s.at >= s.runs.len() {
            let at = s.consumed_client;
            s.diverged = Some(Divergence::Command {
                at,
                expected: String::new(),
                got: String::from_utf8_lossy(buf).into_owned(),
            });
            return Ok(buf.len());
        }
        if s.runs[s.at].direction != b'C' {
            let at = s.consumed_client;
            let expected = String::from_utf8_lossy(&s.runs[s.at].bytes).into_owned();
            s.diverged = Some(Divergence::Command {
                at,
                expected,
                got: String::from_utf8_lossy(buf).into_owned(),
            });
            return Ok(buf.len());
        }
        let off = s.off;
        let run_len = s.runs[s.at].bytes.len();
        let avail = run_len - off;
        let n = avail.min(buf.len());
        if s.runs[s.at].bytes[off..off + n] != buf[..n] {
            let at = s.consumed_client;
            let expected = String::from_utf8_lossy(&s.runs[s.at].bytes[off..run_len]).into_owned();
            s.diverged = Some(Divergence::Command {
                at,
                expected,
                got: String::from_utf8_lossy(buf).into_owned(),
            });
            return Ok(buf.len());
        }
        s.off += n;
        s.consumed_client += n;
        Ok(buf.len())
    }

    fn flush(&mut self) -> IoResult<()> {
        Ok(())
    }
}
