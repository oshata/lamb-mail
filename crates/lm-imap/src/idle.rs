//! IDLE's lifecycle — [04 §2.5](../../../docs/04-mail-engine.md#25-idle-lifecycle).
//!
//! ```text
//! SELECT mailbox → IDLE → wait
//!   ├─ untagged EXISTS/EXPUNGE/FETCH  → DONE, trigger sync, re-IDLE
//!   ├─ 29 min elapsed                 → DONE, NOOP, re-IDLE
//!   ├─ TCP error / timeout            → reconnect with backoff, re-SELECT, re-IDLE
//!   └─ app suspend                    → DONE, close
//! ```
//!
//! # ⚠⚠ Why this is a blocking thread and not an async task
//!
//! HANDOFF recorded from session 7 onward that IDLE "must wait on a socket AND
//! a wakeup AND a cancellation token at once, which the `Read`/`Write` seam
//! cannot express" — and therefore that the transport owed the project an async
//! runtime. **That was assumed rather than measured, and it is not true.**
//!
//! A short socket read timeout expresses the same wait: block for `poll`, and
//! on expiry check the token and the wakeup before going round again. What it
//! costs is latency bounded by `poll` instead of instant delivery, and one OS
//! thread per idling mailbox — which 04 §2.1 caps at 5 per account.
//!
//! ⚠ **`lm-store` already made this exact trade, deliberately**, and its
//! manifest says why: *"a blocking loop on a dedicated thread is both simpler
//! and more honest than occupying a runtime worker for the life of the
//! process."* An IDLE connection is precisely that shape — long-lived, mostly
//! asleep, and doing nothing a scheduler could usefully interleave.
//!
//! The alternative was rewriting `Reader`, `Client` and `Session` as async,
//! which re-anchors **103 tests and 31 perturbation rows** in one change.
//!
//! # ⚠⚠ A read timeout is NOT a truncated stream
//!
//! [`crate`]'s rule 3 says a limit is an error here rather than a partial
//! result, because *"a truncated protocol stream leaves the connection at an
//! unknown offset"*. A timeout looks like that and is not, and the difference
//! is what makes this design safe. **Measured in `reader.rs`, not assumed:**
//! `fill` truncates only the scratch space it just allocated, so every byte
//! already read stays in the buffer, and `read_physical_line` advances `pos`
//! only when it has a complete line. Nothing is consumed by a timeout, so the
//! next call resumes mid-line exactly where it stopped.
//!
//! That is why [`wait`] can treat `WouldBlock`/`TimedOut` as "nothing yet"
//! rather than as a dead connection — and why any OTHER I/O error is still
//! fatal to the connection.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use crate::client::Client;
use crate::response::Untagged;

/// 04 §2.5: "re-issued every 29 min".
///
/// ⚠ 29 rather than 30 because RFC 2177 requires the client to re-issue at
/// least every 29 minutes; servers are entitled to drop an IDLE that outlives
/// it, and a client that waits the full 30 is relying on the server being
/// lenient.
pub const RFC2177_LIMIT: Duration = Duration::from_secs(29 * 60);

/// How the wait ended.
#[derive(Debug)]
pub enum Woke {
    /// Untagged responses arrived — 04 §2.5's first branch. `DONE`, sync,
    /// re-IDLE. ⚠ Carried out rather than merely signalled: the caller needs
    /// to know whether it was an EXISTS or an EXPUNGE to decide what to sync.
    Activity(Vec<Untagged>),
    /// [`RFC2177_LIMIT`] elapsed — `DONE`, `NOOP`, re-IDLE.
    Refresh,
    /// The cancellation predicate returned true.
    Cancelled,
    /// The wakeup predicate returned true — something local wants the
    /// connection back, e.g. a user action that needs the interactive slot.
    Woken,
}

/// What [`wait`] needs from its caller.
///
/// ⚠⚠ `set_read_timeout` is REQUIRED and is not a convenience. Without a read
/// timeout on the underlying socket, `idle_next` blocks until the server says
/// something — which during IDLE may be half an hour — and neither the
/// cancellation nor the wakeup would ever be examined. Passing it in as a
/// closure is what makes that structural: `wait` sets the timeout itself
/// rather than documenting that somebody else must.
pub struct Waiting<'a> {
    /// Applied to the socket before the loop starts.
    pub set_read_timeout: &'a dyn Fn(Duration) -> std::io::Result<()>,
    /// True when the caller wants the wait abandoned. 02 §4's token, read
    /// through a closure so this crate stays free of `tokio`.
    pub cancelled: &'a dyn Fn() -> bool,
    /// True when something local wants the connection.
    pub wake: &'a dyn Fn() -> bool,
    /// How long a single blocking read may take, and therefore the worst-case
    /// latency of a cancellation. ⚠ Smaller is more responsive and burns more
    /// syscalls; this is the knob, and it is the caller's.
    pub poll: Duration,
    /// Usually [`RFC2177_LIMIT`]. A parameter so a test need not wait 29
    /// minutes to exercise the refresh branch.
    pub limit: Duration,
}

/// Waits inside an IDLE that has already been started.
///
/// The caller does `idle_start`, then this, then `idle_done` — the command
/// framing stays with the caller because 04 §2.5's branches each end with a
/// different follow-up (`sync`, `NOOP`, close), and hiding `DONE` in here would
/// make that choice this function's.
pub fn wait<R: Read, W: Write>(client: &mut Client<R, W>, w: &Waiting<'_>) -> crate::Result<Woke> {
    (w.set_read_timeout)(w.poll).map_err(crate::Error::Io)?;
    let started = Instant::now();
    let mut seen: Vec<Untagged> = Vec::new();

    loop {
        // ⚠ Checked BEFORE reading, so a caller that cancels before the first
        // poll does not wait one whole interval to find out.
        if (w.cancelled)() {
            return Ok(Woke::Cancelled);
        }
        if (w.wake)() {
            return Ok(Woke::Woken);
        }
        if started.elapsed() >= w.limit {
            return Ok(Woke::Refresh);
        }

        match client.idle_next() {
            Ok(u) => {
                seen.push(u);
                // ⚠ Drain what is already buffered before returning. A server
                // sends `* 5 EXISTS` and `* 2 RECENT` together; returning after
                // the first would leave the second to be mistaken for the reply
                // to whatever command the caller sends next.
                loop {
                    match client.idle_next() {
                        Ok(u) => seen.push(u),
                        Err(e) if is_timeout(&e) => break,
                        // ⚠ A real error after a successful read is still
                        // fatal, but what has been read is worth returning:
                        // the caller can sync it and then rebuild.
                        Err(_) => break,
                    }
                }
                return Ok(Woke::Activity(seen));
            }
            Err(e) if is_timeout(&e) => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Is this the read timeout expiring rather than the connection failing?
///
/// ⚠ BOTH kinds. A socket with `SO_RCVTIMEO` reports `WouldBlock` on Linux and
/// `TimedOut` on Windows and some BSDs, and treating only one as benign makes
/// the loop portable-looking and platform-specific in fact.
fn is_timeout(e: &crate::Error) -> bool {
    matches!(e, crate::Error::Io(io) if matches!(
        io.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ))
}

/// Does this untagged response mean the mailbox changed? — 04 §2.5's first
/// branch.
///
/// ⚠ `RECENT` is deliberately NOT in this list. It accompanies `EXISTS` rather
/// than standing for a change of its own, and treating it as one would trigger
/// a second sync for every arrival.
pub fn is_mailbox_change(u: &Untagged) -> bool {
    matches!(
        u,
        Untagged::Exists(_) | Untagged::Expunge(_) | Untagged::Fetch(_) | Untagged::Vanished { .. }
    )
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A reader that times out a fixed number of times before yielding bytes.
    ///
    /// ⚠ It returns `WouldBlock`, which is what `SO_RCVTIMEO` produces on
    /// Linux — the same error the real socket gives, so the loop under test is
    /// the loop that will run.
    struct Timeouts {
        remaining: Cell<usize>,
        then: Cursor<Vec<u8>>,
    }

    impl Timeouts {
        fn new(n: usize, then: &str) -> Self {
            Timeouts {
                remaining: Cell::new(n),
                then: Cursor::new(then.as_bytes().to_vec()),
            }
        }
    }

    impl Read for Timeouts {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.remaining.get();
            if n > 0 {
                self.remaining.set(n - 1);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "read timeout",
                ));
            }
            self.then.read(buf)
        }
    }

    fn waiting<'a>(
        cancelled: &'a dyn Fn() -> bool,
        wake: &'a dyn Fn() -> bool,
        limit: Duration,
    ) -> Waiting<'a> {
        Waiting {
            set_read_timeout: &|_| Ok(()),
            cancelled,
            wake,
            poll: Duration::from_millis(1),
            limit,
        }
    }

    fn client_over(r: Timeouts) -> Client<Timeouts, Vec<u8>> {
        Client::new(r, Vec::new())
    }

    /// ⚠⚠ THE PROPERTY THE WHOLE DESIGN RESTS ON: a read timeout is not a
    /// broken connection. The reader times out twice and then delivers a real
    /// EXISTS, and the wait must return the EXISTS rather than an error.
    #[test]
    fn timeouts_are_not_errors_and_the_response_still_arrives() {
        let mut c = client_over(Timeouts::new(2, "* 5 EXISTS\r\n"));
        let never = || false;
        let w = waiting(&never, &never, Duration::from_secs(60));
        match wait(&mut c, &w).expect("a timeout must not fail the wait") {
            Woke::Activity(us) => {
                assert_eq!(us.len(), 1, "{us:?}");
                assert!(is_mailbox_change(&us[0]), "{:?}", us[0]);
            }
            other => panic!("expected activity, got {other:?}"),
        }
    }

    /// ⚠ Everything already buffered is drained. A server sends `* 5 EXISTS`
    /// and `* 2 RECENT` in one write; returning after the first would leave the
    /// second in the stream, where it would be read as the reply to whatever
    /// command the caller sends next.
    #[test]
    fn every_response_in_one_write_is_drained_not_just_the_first() {
        let mut c = client_over(Timeouts::new(0, "* 5 EXISTS\r\n* 2 RECENT\r\n"));
        let never = || false;
        let w = waiting(&never, &never, Duration::from_secs(60));
        match wait(&mut c, &w).unwrap() {
            Woke::Activity(us) => assert_eq!(us.len(), 2, "{us:?}"),
            other => panic!("expected activity, got {other:?}"),
        }
    }

    /// Cancellation is honoured, and honoured BEFORE the first read — a caller
    /// that cancels immediately should not wait one whole poll interval.
    #[test]
    fn cancellation_is_checked_before_the_first_read() {
        let reads = AtomicUsize::new(0);
        // Never yields: if the loop read at all, this would block forever
        // rather than return, so reaching the assertion proves it did not.
        let mut c = client_over(Timeouts::new(usize::MAX, ""));
        let cancelled = || {
            reads.fetch_add(1, Ordering::SeqCst);
            true
        };
        let never = || false;
        let w = waiting(&cancelled, &never, Duration::from_secs(60));
        assert!(matches!(wait(&mut c, &w).unwrap(), Woke::Cancelled));
        assert_eq!(reads.load(Ordering::SeqCst), 1, "checked exactly once");
    }

    #[test]
    fn a_local_wakeup_ends_the_wait() {
        let mut c = client_over(Timeouts::new(usize::MAX, ""));
        let never = || false;
        let woken = AtomicBool::new(true);
        let wake = || woken.load(Ordering::SeqCst);
        let w = waiting(&never, &wake, Duration::from_secs(60));
        assert!(matches!(wait(&mut c, &w).unwrap(), Woke::Woken));
    }

    /// 04 §2.5's second branch. ⚠ `limit` is a parameter precisely so this can
    /// be exercised without waiting 29 minutes — a branch that can only be
    /// tested by waiting half an hour is a branch nobody tests.
    #[test]
    fn the_rfc2177_limit_ends_the_wait_for_a_refresh() {
        let mut c = client_over(Timeouts::new(usize::MAX, ""));
        let never = || false;
        let w = waiting(&never, &never, Duration::from_millis(0));
        assert!(matches!(wait(&mut c, &w).unwrap(), Woke::Refresh));
        assert_eq!(RFC2177_LIMIT, Duration::from_secs(29 * 60));
    }

    /// ⚠ A genuine I/O error is still fatal. The whole design depends on
    /// telling these apart, so this asserts the other side of `is_timeout`.
    #[test]
    fn a_real_io_error_is_not_swallowed_as_a_timeout() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "peer went away",
                ))
            }
        }
        let mut c = Client::new(Broken, Vec::new());
        let never = || false;
        let w = Waiting {
            set_read_timeout: &|_| Ok(()),
            cancelled: &never,
            wake: &never,
            poll: Duration::from_millis(1),
            limit: Duration::from_secs(60),
        };
        assert!(
            wait(&mut c, &w).is_err(),
            "a reset must not look like a timeout"
        );
    }

    /// ⚠ RECENT is not a change. It rides along with EXISTS, and counting it
    /// would trigger a second sync for every arriving message.
    #[test]
    fn recent_is_not_treated_as_a_mailbox_change() {
        let mut c = client_over(Timeouts::new(0, "* 5 EXISTS\r\n* 2 RECENT\r\n"));
        let never = || false;
        let w = waiting(&never, &never, Duration::from_secs(60));
        let Woke::Activity(us) = wait(&mut c, &w).unwrap() else {
            panic!("expected activity")
        };
        let changes = us.iter().filter(|u| is_mailbox_change(u)).count();
        assert_eq!(changes, 1, "only the EXISTS is a change: {us:?}");
    }

    /// ⚠ The read timeout is applied by `wait` itself, not left to the caller.
    /// Without it the loop blocks on a socket that may say nothing for half an
    /// hour and neither predicate is ever examined.
    #[test]
    fn the_read_timeout_is_applied_by_the_wait_not_assumed() {
        let applied = Cell::new(None);
        let set = |d: Duration| {
            applied.set(Some(d));
            Ok(())
        };
        let mut c = client_over(Timeouts::new(0, "* 5 EXISTS\r\n"));
        let never = || false;
        let w = Waiting {
            set_read_timeout: &set,
            cancelled: &never,
            wake: &never,
            poll: Duration::from_millis(250),
            limit: Duration::from_secs(60),
        };
        let _ = wait(&mut c, &w).unwrap();
        assert_eq!(applied.get(), Some(Duration::from_millis(250)));
    }
}
