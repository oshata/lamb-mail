//! 04 §2.5's IDLE watcher — the loop that turns an untagged `EXISTS` into a
//! [`crate::engine::Command::Push`].
//!
//! ```text
//!   SELECT mailbox → IDLE → wait
//!     ├─ untagged EXISTS/EXPUNGE/FETCH/VANISHED → DONE, PUSH, re-IDLE
//!     ├─ RFC 2177 limit elapsed                 → DONE, NOOP, re-IDLE
//!     ├─ cancelled (suspend / shutdown)         → DONE, return
//!     └─ woken (something local wants it)       → DONE, return
//! ```
//!
//! # ⚠⚠ Why this owns a connection OUTSIDE 04 §2.1's pool
//!
//! The obvious design is to lease one. It does not work, and the reason is not
//! aesthetic — decided 2026-08-27 after three separate hazards, each of which
//! is a property of the pool being right about PASSES:
//!
//! 1. **[`crate::pool::Pool`] is not reachable from another thread.** It lives
//!    as a plain field on `lm-app`'s Runner, behind no lock, driven from the
//!    engine thread. A watcher thread cannot take a lease without putting a
//!    mutex on the pass path.
//! 2. **`Pool::close_all` would not close it.** That function closes only
//!    RESTING connections, on the stated ground that checked-out ones are
//!    "mid-pass and will `discard` or `give_back` themselves". True of a pass,
//!    which ends. False of a watcher holding a lease for 29 minutes — so a
//!    suspend would leave exactly the socket IDLE is sitting on open.
//! 3. **Slot starvation would be SILENT.** A watcher holding the only slot on a
//!    server that advertises one makes every background pass fail with
//!    [`crate::pool::PoolError::Exhausted`] — which that type documents as
//!    *"NOT an error the breaker should count"*. So the breaker never opens,
//!    and `AccountState::last_error` has one writer that this is not, so
//!    nothing surfaces or logs it. The account simply stops syncing while every
//!    indicator says it is healthy.
//!
//! ⚠ The cost of owning one instead, stated rather than discovered later: this
//! connection is invisible to the pool's accounting, so our real concurrency
//! against a server is pool-max PLUS one per watcher. Gmail's limit is 15 and
//! it drops the OLDEST connection when exceeded — silently, and the oldest is
//! precisely the one sitting in IDLE. [`WatchLimits::reserve`] is what keeps
//! that honest, and it is the caller's to set.
//!
//! ✅ **THE CEILING IS ENFORCED SINCE 2026-08-28 — [`WatchLimits::pool_ceiling`]
//! is the caller [`crate::pool::Pool::limit_to`] did not have, and the consumer
//! `reserve` did not have.** A watched account now opens `DEFAULT_MAX`
//! connections IN TOTAL (4), not `DEFAULT_MAX` plus one per watcher (5).
//!
//! ⚠⚠ **BUT NOT THE WAY 04 §2.1 DESCRIBES, BECAUSE 04 §2.1 CANNOT BE
//! IMPLEMENTED AS WRITTEN.** *"Servers advertising a connection limit lower
//! than the configured pool get the lower value"* names a mechanism IMAP does
//! not have: no capability carries a connection count, and
//! [`lm_imap::Capabilities`] is an opaque set of NAMES for exactly that reason.
//! ❗ That — and not neglect — is why `limit_to` sat callerless: there was
//! nothing to feed it. The only real signals are FAILURES (a `BYE` greeting, a
//! `NO [ALERT]`), which arrive after the damage, and a reactive path off those
//! is **not built**.
//!
//! ⚠ So the limit enforced is OURS, applied to our own out-of-pool use — the
//! part we can actually know. What this replaced was safe by ARITHMETIC
//! (4 + 1 is well under Gmail's 15) rather than safe by the rule.
//!
//! ~~❗ **STILL AN ABSENCE, so it is not read as more than it is:** the
//! reservation is never RELEASED. A watcher that gives up permanently (the
//! `tx_err` return in `lm-app`'s `supervise`) leaves its account's pool
//! tightened by one for the life of the process.~~
//! ✅ **RELEASED SINCE 2026-08-28 — `lm_app::watch_reserve`.** The reservation
//! is now a live per-account fact the Runner asks for on every pass, held by a
//! guard for the watcher thread's lifetime.
//! ❗❗ **AND THE EXIT NAMED ABOVE WAS THE WRONG ONE.** Measured before
//! building: `supervise`'s two permanent exits are the `stop` flag and
//! `tx_err`, and BOTH mean the engine is already gone — `d.tx`'s only receiver
//! lives in the engine thread, which owns the `Runner` and every pool in it. A
//! release there frees a slot on a pool being dropped in the same instant, so
//! it changes nothing anything can observe. What WAS observable, and is now
//! fixed, is the account whose watcher **failed to spawn**: `spawn_all` reports
//! and carries on, and that account polled a slot short for the life of the
//! process to leave room for a watcher that never existed.
//!
//! # ⚠ Generic over the connection, like `Pool<C>` and `run_pass_on`
//!
//! Every branch below is reachable against a fake. A watcher tested only
//! against a real server can exercise `Activity` and little else — `Refresh`
//! needs 29 minutes, and the ordering guarantee on the way out cannot be
//! provoked to order at all.

use std::time::Duration;

use crate::driver::{DriverError, ImapConnection};
use crate::schedule::Target;

/// What a watcher needs from a connection. See the module docs on why this is
/// a trait rather than [`ImapConnection`] directly.
pub trait WatchConnection {
    /// The server's tag for an in-flight `IDLE`, opaque to this module.
    ///
    /// ⚠ An associated type rather than [`lm_imap::Tag`], and NOT for
    /// generality: `Tag`'s field is private, so a fake cannot construct one and
    /// naming it here would have made every branch below testable only against
    /// a real server. The watcher never inspects a tag — it takes one from
    /// `idle_start` and hands it back to `idle_done` — so it has no business
    /// naming the type.
    type Tag;

    fn select_for_watch(&mut self, mailbox: &str) -> Result<(), DriverError>;
    fn idle_start(&mut self) -> Result<Self::Tag, DriverError>;
    fn idle_wait(
        &mut self,
        cancelled: &dyn Fn() -> bool,
        wake: &dyn Fn() -> bool,
        poll: Duration,
        limit: Duration,
    ) -> Result<lm_imap::Woke, DriverError>;
    fn idle_done(&mut self, tag: Self::Tag) -> Result<(), DriverError>;
    fn noop(&mut self) -> Result<(), DriverError>;
}

impl WatchConnection for ImapConnection {
    type Tag = lm_imap::Tag;

    fn select_for_watch(&mut self, mailbox: &str) -> Result<(), DriverError> {
        ImapConnection::select_for_watch(self, mailbox)
    }
    fn idle_start(&mut self) -> Result<lm_imap::Tag, DriverError> {
        ImapConnection::idle_start(self)
    }
    fn idle_wait(
        &mut self,
        cancelled: &dyn Fn() -> bool,
        wake: &dyn Fn() -> bool,
        poll: Duration,
        limit: Duration,
    ) -> Result<lm_imap::Woke, DriverError> {
        ImapConnection::idle(self, cancelled, wake, poll, limit)
    }
    fn idle_done(&mut self, tag: lm_imap::Tag) -> Result<(), DriverError> {
        ImapConnection::idle_done(self, tag)
    }
    fn noop(&mut self) -> Result<(), DriverError> {
        ImapConnection::noop(self)
    }
}

/// The knobs 04 §2.5 leaves to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchLimits {
    /// How long a single blocking read may take, and therefore the worst-case
    /// latency of a cancellation.
    ///
    /// ⚠⚠ THIS BOUNDS THE SUSPEND PATH. `logind`'s `InhibitDelayMaxSec` is 5 s
    /// on the machine 04 §2.5 was measured on, and a watcher that has not
    /// noticed cancellation by then suspends with its socket open — the exact
    /// state the teardown exists to prevent. `imap-idle-live` measured 620 ms
    /// at `poll = 200 ms`; anything approaching the inhibit delay is wrong.
    pub poll: Duration,
    /// Usually [`lm_imap::RFC2177_LIMIT`]. A parameter so a test need not wait
    /// 29 minutes to reach the refresh branch.
    pub limit: Duration,
    /// ⚠ How many connections this watcher costs the account, for the caller's
    /// own accounting against what the server advertised. The watcher does not
    /// enforce it — it cannot, it does not own the pool — but a caller that
    /// ignores it will exceed a server's limit by exactly the number of
    /// watchers it started, and on Gmail that silently kills the oldest
    /// connection, which is this one.
    pub reserve: usize,
}

impl WatchLimits {
    /// How many pool slots are left for passes once this watcher has taken its
    /// reservation — or `None` when a watcher must not be started at all.
    ///
    /// ⚠⚠ **THIS IS WHAT FINALLY CONSUMES [`WatchLimits::reserve`], and what
    /// gives [`crate::pool::Pool::limit_to`] its first caller outside tests.**
    /// Until it existed the watcher's connection was simply not in the
    /// accounting: `max` stayed at [`crate::pool::DEFAULT_MAX`] and an account
    /// opened `DEFAULT_MAX + watchers` sockets. That was safe by ARITHMETIC —
    /// 4 + 1 is under Gmail's 15 — and safe by accident, which is a different
    /// thing from safe by the rule.
    ///
    /// ⚠ **04 §2.1's sentence cannot be implemented as written, and this is the
    /// honest reading of it.** *"Servers advertising a connection limit"*
    /// describes a mechanism IMAP does not have — there is no capability that
    /// carries a connection count, and `Capabilities` is an opaque string set
    /// precisely because every capability it holds is a name and nothing more.
    /// The only real signals are failures (a `BYE` greeting, a `NO [ALERT]`),
    /// which arrive after the damage. So the limit this enforces is OURS,
    /// applied to our own out-of-pool use — the part we can actually know.
    ///
    /// ⚠ `None` rather than a saturating zero. A pool with no slots is an
    /// account that never syncs, and `Pool::new` already floors `max` at 1 — so
    /// a zero here would be silently rounded up into exactly the starvation it
    /// was meant to prevent, and `PoolError::Exhausted` is explicitly not
    /// counted by the breaker (`pool.rs`), so nothing would ever report it.
    pub fn pool_ceiling(&self, configured: usize) -> Option<usize> {
        match configured.checked_sub(self.reserve) {
            Some(left) if left >= 1 => Some(left),
            _ => None,
        }
    }
}

impl Default for WatchLimits {
    fn default() -> Self {
        WatchLimits {
            poll: Duration::from_millis(200),
            limit: lm_imap::RFC2177_LIMIT,
            reserve: 1,
        }
    }
}

/// Why a watcher stopped.
///
/// ⚠ Every variant is a REASON, not a severity. The caller decides whether to
/// reconnect, and it needs to distinguish "the user is suspending" from "the
/// server hung up" to do it — a single `Err` would collapse exactly that.
#[derive(Debug)]
pub enum Stopped {
    /// The cancellation predicate went true — suspend or shutdown.
    ///
    /// ⚠ NOT an error and must never open a breaker. The connection was closed
    /// deliberately and the account is fine.
    Cancelled,
    /// The wake predicate went true — something local wants the connection.
    Woken,
    /// The dialogue failed. By `lm-imap`'s rule 3 this is fatal to the
    /// connection: the caller must open a new one, not retry on this.
    Failed(DriverError),
}

/// One `IDLE` cycle: `IDLE` → wait → `DONE`, plus whatever the branch owes.
///
/// Returns `Ok(true)` when the caller should keep looping, `Ok(false)` never —
/// the loop ends by returning [`Stopped`], which is why this returns the
/// pushes it made rather than a bare bool.
///
/// # ⚠⚠ `DONE` IS SENT ON EVERY BRANCH, INCLUDING THE ONES THAT RETURN
///
/// A connection left inside IDLE will not answer anything else. On the
/// cancelled branch the caller is about to drop the connection anyway, so the
/// `DONE` looks pointless — it is not, because [`Stopped::Woken`] hands the
/// connection BACK for reuse, and a `Woken` that skipped `DONE` would return a
/// socket that is open, authenticated, and deaf.
fn cycle<C: WatchConnection>(
    conn: &mut C,
    target: Target,
    limits: WatchLimits,
    cancelled: &dyn Fn() -> bool,
    wake: &dyn Fn() -> bool,
    on_change: &mut dyn FnMut(Target),
) -> Result<(), Stopped> {
    let tag = conn.idle_start().map_err(Stopped::Failed)?;

    let woke = conn.idle_wait(cancelled, wake, limits.poll, limits.limit);

    // ⚠⚠ `DONE` BEFORE THE WAIT'S RESULT IS EXAMINED, and the order is the
    // point. Matching on `woke` first and calling `idle_done` inside the arms
    // put the `?` on the error path ahead of the `DONE`, which is how a failed
    // wait used to leave the connection mid-IDLE. The wait's error is held and
    // returned below.
    let done = conn.idle_done(tag);

    let woke = match woke {
        Ok(w) => w,
        // ⚠ The WAIT's error wins over the `DONE`'s. The wait is what actually
        // failed; a `DONE` written to an already-broken socket fails too, and
        // reporting that second failure would name the symptom, not the cause.
        Err(e) => return Err(Stopped::Failed(e)),
    };
    done.map_err(Stopped::Failed)?;

    match woke {
        lm_imap::Woke::Activity(untagged) => {
            // ⚠ FILTERED, not counted. A server may send untagged responses
            // that say nothing about the mailbox contents — and waking the
            // engine for those would turn IDLE into a poll with extra steps.
            if untagged.iter().any(lm_imap::is_mailbox_change) {
                on_change(target);
            }
            Ok(())
        }
        // 04 §2.5: DONE, NOOP, re-IDLE. The `NOOP` is what proves the socket is
        // still alive after up to 29 minutes of silence — without it a dead
        // connection would be discovered only by the next `IDLE`, which is one
        // more round trip further from the truth.
        lm_imap::Woke::Refresh => conn.noop().map_err(Stopped::Failed),
        lm_imap::Woke::Cancelled => Err(Stopped::Cancelled),
        lm_imap::Woke::Woken => Err(Stopped::Woken),
    }
}

/// Watch one mailbox until cancelled, woken, or broken.
///
/// ⚠ `on_change` is called with the target that changed, on the WATCHER's
/// thread. It must not block — in `lm-app` it is an `mpsc::Sender::send`, which
/// is the whole reason [`crate::engine::Command::Push`] exists.
pub fn watch<C: WatchConnection>(
    conn: &mut C,
    mailbox: &str,
    target: Target,
    limits: WatchLimits,
    cancelled: &dyn Fn() -> bool,
    wake: &dyn Fn() -> bool,
    on_change: &mut dyn FnMut(Target),
) -> Stopped {
    // ⚠ Checked BEFORE the SELECT. A watcher started as the machine suspends
    // would otherwise open a mailbox it is about to abandon, and on a slow
    // server that SELECT is the round trip that overruns the inhibit delay.
    if cancelled() {
        return Stopped::Cancelled;
    }

    if let Err(e) = conn.select_for_watch(mailbox) {
        return Stopped::Failed(e);
    }

    loop {
        match cycle(conn, target, limits, cancelled, wake, on_change) {
            Ok(()) => {}
            Err(s) => return s,
        }
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod ceiling_tests {
    use super::*;

    #[test]
    fn a_watcher_costs_the_pool_its_reservation() {
        let l = WatchLimits::default();
        assert_eq!(l.reserve, 1);
        assert_eq!(
            l.pool_ceiling(crate::pool::DEFAULT_MAX),
            Some(3),
            "the watcher's connection must come out of our ceiling, not sit beside it"
        );
    }

    #[test]
    fn a_watcher_that_would_starve_the_pool_is_refused() {
        // ⚠⚠ The three-layer silent failure this exists to prevent: a watcher
        // holding the only slot makes every pass `PoolError::Exhausted`, which
        // `pool.rs` says explicitly the breaker must NOT count, and
        // `last_error` has one writer so nothing logs or surfaces it. An
        // account that never syncs, a breaker that reads healthy, no log line.
        let l = WatchLimits {
            reserve: 1,
            ..WatchLimits::default()
        };
        assert_eq!(l.pool_ceiling(1), None, "1 - 1 leaves nothing to sync with");
        assert_eq!(
            l.pool_ceiling(2),
            Some(1),
            "1 slot is thin but it is not zero"
        );
    }

    #[test]
    fn a_reservation_larger_than_the_pool_does_not_wrap() {
        let l = WatchLimits {
            reserve: 9,
            ..WatchLimits::default()
        };
        // ⚠ `checked_sub`, not saturating: a `usize` underflow here would
        // produce an enormous ceiling and read as permission for 18 quintillion
        // connections.
        assert_eq!(l.pool_ceiling(4), None);
    }

    #[test]
    fn a_watcher_reserving_nothing_leaves_the_ceiling_alone() {
        let l = WatchLimits {
            reserve: 0,
            ..WatchLimits::default()
        };
        assert_eq!(l.pool_ceiling(4), Some(4));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// What the fake was asked to do, in order. ⚠ The ORDER is the assertion in
    /// two of the tests below, not a debugging aid.
    #[derive(Debug, PartialEq, Eq, Clone)]
    enum Step {
        Select(String),
        Start,
        Wait,
        Done,
        Noop,
    }

    struct Fake {
        steps: RefCell<Vec<Step>>,
        /// Answers for successive `idle_wait` calls.
        script: RefCell<Vec<Result<lm_imap::Woke, DriverError>>>,
        select_fails: bool,
        done_fails: bool,
        noop_fails: bool,
    }

    impl Fake {
        fn new(script: Vec<Result<lm_imap::Woke, DriverError>>) -> Self {
            Fake {
                steps: RefCell::new(Vec::new()),
                script: RefCell::new(script),
                select_fails: false,
                done_fails: false,
                noop_fails: false,
            }
        }
        fn steps(&self) -> Vec<Step> {
            self.steps.borrow().clone()
        }
    }

    fn imap_err() -> DriverError {
        DriverError::Imap(lm_imap::Error::Malformed("fake"))
    }

    impl WatchConnection for Fake {
        /// ⚠ `()` — the watcher must not care, and this is what proves it.
        type Tag = ();

        fn select_for_watch(&mut self, mailbox: &str) -> Result<(), DriverError> {
            self.steps.borrow_mut().push(Step::Select(mailbox.into()));
            if self.select_fails {
                return Err(imap_err());
            }
            Ok(())
        }
        fn idle_start(&mut self) -> Result<(), DriverError> {
            self.steps.borrow_mut().push(Step::Start);
            Ok(())
        }
        fn idle_wait(
            &mut self,
            _cancelled: &dyn Fn() -> bool,
            _wake: &dyn Fn() -> bool,
            _poll: Duration,
            _limit: Duration,
        ) -> Result<lm_imap::Woke, DriverError> {
            self.steps.borrow_mut().push(Step::Wait);
            self.script
                .borrow_mut()
                .pop()
                .unwrap_or(Ok(lm_imap::Woke::Cancelled))
        }
        fn idle_done(&mut self, _tag: ()) -> Result<(), DriverError> {
            self.steps.borrow_mut().push(Step::Done);
            if self.done_fails {
                return Err(imap_err());
            }
            Ok(())
        }
        fn noop(&mut self) -> Result<(), DriverError> {
            self.steps.borrow_mut().push(Step::Noop);
            if self.noop_fails {
                return Err(imap_err());
            }
            Ok(())
        }
    }

    fn t() -> Target {
        Target {
            account_id: 7,
            mailbox_id: 3,
        }
    }

    fn never() -> impl Fn() -> bool {
        || false
    }

    fn exists() -> lm_imap::Woke {
        lm_imap::Woke::Activity(vec![lm_imap::Untagged::Exists(1)])
    }

    #[test]
    fn a_mailbox_change_pushes_its_target_and_the_watch_continues() {
        // ⚠ `script` is popped from the END.
        let mut f = Fake::new(vec![Ok(lm_imap::Woke::Cancelled), Ok(exists())]);
        let mut pushed = Vec::new();
        let s = watch(
            &mut f,
            "INBOX",
            t(),
            WatchLimits::default(),
            &never(),
            &never(),
            &mut |x| pushed.push(x),
        );
        assert!(matches!(s, Stopped::Cancelled), "{s:?}");
        assert_eq!(pushed, vec![t()], "the EXISTS must push exactly once");
    }

    #[test]
    fn an_untagged_that_is_not_a_mailbox_change_pushes_nothing() {
        // ⚠⚠ THE CASE THAT MAKES IDLE WORTH HAVING. If any untagged response
        // pushed, IDLE would be a poll with extra steps and more sockets.
        let mut f = Fake::new(vec![
            Ok(lm_imap::Woke::Cancelled),
            Ok(lm_imap::Woke::Activity(vec![lm_imap::Untagged::Recent(0)])),
        ]);
        let mut pushed = Vec::new();
        let s = watch(
            &mut f,
            "INBOX",
            t(),
            WatchLimits::default(),
            &never(),
            &never(),
            &mut |x| pushed.push(x),
        );
        assert!(matches!(s, Stopped::Cancelled), "{s:?}");
        assert!(pushed.is_empty(), "a RECENT is not a mailbox change");
    }

    #[test]
    fn the_refresh_branch_noops_and_re_idles() {
        let mut f = Fake::new(vec![
            Ok(lm_imap::Woke::Cancelled),
            Ok(lm_imap::Woke::Refresh),
        ]);
        let mut pushed = Vec::new();
        let s = watch(
            &mut f,
            "INBOX",
            t(),
            WatchLimits::default(),
            &never(),
            &never(),
            &mut |x| pushed.push(x),
        );
        assert!(matches!(s, Stopped::Cancelled), "{s:?}");
        assert!(pushed.is_empty(), "a refresh is not a change");
        assert_eq!(
            f.steps(),
            vec![
                Step::Select("INBOX".into()),
                Step::Start,
                Step::Wait,
                Step::Done,
                Step::Noop,
                Step::Start,
                Step::Wait,
                Step::Done,
            ],
            "RFC 2177's refresh is DONE, NOOP, re-IDLE — in that order"
        );
    }

    #[test]
    fn done_is_sent_on_the_cancelled_branch_too() {
        // ⚠⚠ THE ORDERING GUARANTEE, AND IT CANNOT BE PROVOKED AGAINST A REAL
        // SERVER TO ORDER. A `Woken` hands the connection back for reuse, and
        // one that skipped DONE returns a socket that is open, authenticated
        // and deaf to every subsequent command.
        let mut f = Fake::new(vec![Ok(lm_imap::Woke::Cancelled)]);
        let s = watch(
            &mut f,
            "INBOX",
            t(),
            WatchLimits::default(),
            &never(),
            &never(),
            &mut |_| {},
        );
        assert!(matches!(s, Stopped::Cancelled), "{s:?}");
        assert_eq!(
            f.steps(),
            vec![
                Step::Select("INBOX".into()),
                Step::Start,
                Step::Wait,
                Step::Done
            ],
            "DONE must follow the wait even when the wait says stop"
        );
    }

    #[test]
    fn done_is_sent_when_the_wait_itself_fails() {
        // ⚠ The connection is broken, but it is the CALLER that decides to drop
        // it — and until it does, this type must not leave it mid-IDLE.
        let mut f = Fake::new(vec![Err(imap_err())]);
        let s = watch(
            &mut f,
            "INBOX",
            t(),
            WatchLimits::default(),
            &never(),
            &never(),
            &mut |_| {},
        );
        assert!(matches!(s, Stopped::Failed(_)), "{s:?}");
        assert!(
            f.steps().contains(&Step::Done),
            "DONE must be attempted even when the wait failed: {:?}",
            f.steps()
        );
    }

    #[test]
    fn a_wait_failure_wins_over_a_done_failure() {
        // ⚠⚠ Both fail. Reporting the DONE's error would name the symptom — a
        // write to an already-broken socket — instead of the cause.
        let mut f = Fake::new(vec![Err(DriverError::Unsupported("the real cause"))]);
        f.done_fails = true;
        let s = watch(
            &mut f,
            "INBOX",
            t(),
            WatchLimits::default(),
            &never(),
            &never(),
            &mut |_| {},
        );
        match s {
            Stopped::Failed(DriverError::Unsupported(w)) => assert_eq!(w, "the real cause"),
            other => panic!("the wait's error must win, got {other:?}"),
        }
    }

    #[test]
    fn cancellation_is_checked_before_the_select() {
        // ⚠ A watcher started as the machine suspends must not open a mailbox
        // it is about to abandon — on a slow server that SELECT is the round
        // trip that overruns logind's inhibit delay.
        let mut f = Fake::new(vec![]);
        let s = watch(
            &mut f,
            "INBOX",
            t(),
            WatchLimits::default(),
            &|| true,
            &never(),
            &mut |_| {},
        );
        assert!(matches!(s, Stopped::Cancelled), "{s:?}");
        assert!(
            f.steps().is_empty(),
            "nothing may be sent when cancelled before the start: {:?}",
            f.steps()
        );
    }

    #[test]
    fn a_failed_select_stops_without_idling() {
        let mut f = Fake::new(vec![]);
        f.select_fails = true;
        let s = watch(
            &mut f,
            "INBOX",
            t(),
            WatchLimits::default(),
            &never(),
            &never(),
            &mut |_| {},
        );
        assert!(matches!(s, Stopped::Failed(_)), "{s:?}");
        assert_eq!(
            f.steps(),
            vec![Step::Select("INBOX".into())],
            "a mailbox that will not SELECT must not be IDLEd on"
        );
    }

    #[test]
    fn a_failed_noop_on_the_refresh_branch_stops_the_watch() {
        // ⚠ The NOOP exists to discover a socket that died during a 29-minute
        // silence. Continuing past its failure would re-IDLE on a dead
        // connection and wait another 29 minutes to notice.
        let mut f = Fake::new(vec![Ok(lm_imap::Woke::Refresh)]);
        f.noop_fails = true;
        let s = watch(
            &mut f,
            "INBOX",
            t(),
            WatchLimits::default(),
            &never(),
            &never(),
            &mut |_| {},
        );
        assert!(
            matches!(s, Stopped::Failed(_)),
            "a NOOP failure must stop the watch, got {s:?}"
        );
    }

    #[test]
    fn the_default_poll_is_well_under_loginds_inhibit_delay() {
        // ⚠⚠ NOT A STYLE ASSERTION. `poll` is the worst-case cancellation
        // latency, and the suspend path has `InhibitDelayMaxSec` (5 s on the
        // machine 04 §2.5 was measured on) to finish in. A default that crept
        // up to seconds would suspend with the IDLE socket still open and the
        // only symptom would be a stale connection after resume.
        let d = WatchLimits::default();
        assert!(
            d.poll <= Duration::from_millis(500),
            "default poll {:?} is too close to the inhibit delay",
            d.poll
        );
        assert_eq!(d.limit, lm_imap::RFC2177_LIMIT);
    }
}
