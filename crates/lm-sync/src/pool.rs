//! 04 §2.1's per-account connection pool.
//!
//! ```text
//! per account:  1–4 fetch connections   (idle timeout 5 min)
//!             + 1 reserved interactive slot
//! ```
//!
//! # ⚠⚠ What this unblocks, and it is more than bandwidth
//!
//! Three things in this crate are shaped by its absence, each said out loud
//! where it bites:
//!
//! 1. **No IDLE loop** ([`crate::engine`]) — IDLE needs a connection that
//!    outlives a pass, and `run_pass` opened and closed one per call.
//! 2. **No sleep/wake** — `PrepareForSleep` has nothing to tear down until
//!    connections persist.
//! 3. **Jobs are keyed by ACCOUNT, not mailbox** — a job per mailbox meant a
//!    fresh TCP handshake, TLS handshake, `LOGIN` and `LIST` for every folder
//!    on every poll, which is the traffic shape that gets an account rate
//!    limited. 02 §8's mailbox-level priority is unavailable because of it.
//!
//! # ⚠⚠ A POOL WITHOUT A LIVENESS CHECK IS A DOWNGRADE
//!
//! This is the property the whole design turns on. A pooled connection may have
//! been dropped by the server, a NAT, or a suspend since it was last used, and
//! **nothing about a dead socket is visible until something is written to it**.
//! `lm-imap`'s rule 3 is that every protocol error is fatal to the connection —
//! there is no partial recovery — so handing out a silently-dead connection
//! does not cost a retry, it costs the pass.
//!
//! Opening fresh every time is slow and *always works*. A pool that cannot tell
//! live from dead is strictly worse than the thing it replaces, so
//! [`crate::pool::Pool::take`] `NOOP`s before handing anything back and discards on failure.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 04 §2.1: "Fetch pool | 1–4 connections … idle-timeout 5 min".
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// The default ceiling. ⚠ Lowered, never raised, by what the server advertises.
pub const DEFAULT_MAX: usize = 4;

/// Why a connection is being taken.
///
/// ⚠⚠ THE RESERVED SLOT IS THE WHOLE POINT OF THIS ENUM. 04 §2.1 calls it
/// "Interactive | Reserved slot so a user action never queues behind a
/// backfill". Without it, a backfill holding all four connections makes opening
/// a message wait for a page of mail nobody is looking at — the application
/// feeling slow precisely when the user is watching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// A scheduled or backfill pass. Bounded by `max`.
    Background,
    /// Something a person is waiting for. May exceed `max` by exactly one.
    Interactive,
}

/// One connection resting between uses.
struct Resting<C> {
    conn: C,
    since: Instant,
}

/// What a `take` had to do, so a caller can report it and a test can assert it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Handed back a connection that was already open and answered `NOOP`.
    Reused,
    /// Opened a new one — the pool was empty or had nothing live.
    Opened,
    /// A rested connection failed its `NOOP` and was replaced.
    ///
    /// ⚠ Distinguished from `Opened` because it is the interesting one: a
    /// server that drops connections faster than the idle timeout turns every
    /// reuse into a reconnect, and a pool that silently reports that as
    /// "Opened" hides the fact that pooling is buying nothing.
    ReplacedDead,
}

/// Refusals a take can produce that are not connection errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolError {
    /// Every slot is out and this is a background use.
    ///
    /// ⚠ NOT an error the breaker should count. The account is fine; the caller
    /// asked for more concurrency than 04 §2.1 allows.
    Exhausted { max: usize, out: usize },
}

impl std::fmt::Display for PoolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PoolError::Exhausted { max, out } => {
                write!(f, "all {out} of {max} connections are in use")
            }
        }
    }
}

/// One account's connections.
///
/// ⚠ Generic over the connection type so this is testable without a socket.
/// The real one is `crate::driver::ImapConnection`; every test below drives a
/// fake whose `NOOP` can be made to fail on demand, which is the case that
/// matters and the one a live server will not reproduce to order.
pub struct Pool<C> {
    resting: Vec<Resting<C>>,
    /// How many are checked out right now.
    ///
    /// ⚠⚠ SHARED WITH EVERY OUTSTANDING [`Lease`] SO IT CANNOT LEAK. This was
    /// a plain `usize` and the caller had to remember to return or discard —
    /// which meant every `?` on the unhappy path silently lost a slot until the
    /// pool was permanently exhausted. A counter only correct when the caller
    /// is careful is a counter that is wrong on the day a server misbehaves,
    /// which is the day it matters.
    out: Arc<AtomicUsize>,
    /// The EFFECTIVE ceiling — always `min(configured, server_limit)`. Every
    /// reader inside this module uses this, so the split below is invisible to
    /// `take` and to [`Pool::max`].
    max: usize,
    /// What the CALLER configured: 04 §2.1's `DEFAULT_MAX` less any watcher
    /// reservation. `sync_engine` recomputes it EVERY PASS.
    configured: usize,
    /// What the SERVER has told us it will allow, learned from `NO [LIMIT]` on
    /// login. `None` until one says so.
    ///
    /// ⚠⚠ SEPARATE FROM `configured`, AND THAT IS THE WHOLE REASON IT EXISTS.
    /// `sync_engine` calls `set_max(ceiling)` on every pass, so a reactive
    /// limit written into the same field would be overwritten on the next tick
    /// — a caller that provably alters nothing while making the rule look
    /// implemented. `sync_engine.rs` predicted exactly this in a comment before
    /// there was any such caller: *"A future caller of `limit_to` would be
    /// overwritten here."*
    /// ⚠ NEVER WIDENS. It only ever takes the lower of what it holds and what
    /// a new refusal implies, matching [`Pool::limit_to`]'s only-lowers rule.
    /// A server limit is not forgotten because a later pass went well; it is
    /// forgotten when the process ends.
    server_limit: Option<usize>,
    idle_timeout: Duration,
}

/// A checked-out connection.
///
/// ⚠⚠ DROPPING THIS RELEASES THE SLOT AND CLOSES THE CONNECTION. That is the
/// correct behaviour for the error path: `lm-imap`'s rule 3 makes every
/// protocol error fatal to the connection, so one that failed mid-pass must
/// never go back into the pool. The caller opts IN to reuse by calling
/// [`Pool::give_back`]; doing nothing is the safe default rather than the
/// dangerous one.
pub struct Lease<C> {
    conn: Option<C>,
    out: Arc<AtomicUsize>,
}

impl<C> Lease<C> {
    pub fn get_mut(&mut self) -> &mut C {
        self.conn
            .as_mut()
            .expect("a lease always holds its connection")
    }
}

impl<C> Drop for Lease<C> {
    fn drop(&mut self) {
        self.out.fetch_sub(1, Ordering::SeqCst);
    }
}

impl<C> Pool<C> {
    pub fn new(max: usize) -> Self {
        Pool {
            resting: Vec::new(),
            out: Arc::new(AtomicUsize::new(0)),
            // ⚠ At least one. A `max` of zero is a pool that can never hand
            // anything out, which would present as an account that never syncs.
            max: max.max(1),
            configured: max.max(1),
            server_limit: None,
            idle_timeout: IDLE_TIMEOUT,
        }
    }

    /// 04 §2.1: "Servers advertising a connection limit lower than the
    /// configured pool get the lower value."
    ///
    /// ⚠⚠ LOWER ONLY, NEVER HIGHER. A server that advertises 50 does not earn
    /// 50 connections from us — the ceiling is ours and the advertisement can
    /// only tighten it. Gmail's limit is 15 and it drops the OLDEST connection
    /// when exceeded, so exceeding it does not fail loudly: it silently kills
    /// the connection an IDLE loop is sitting on.
    pub fn limit_to(&mut self, advertised: usize) {
        if advertised >= 1 {
            self.set_max(self.configured.min(advertised));
        }
    }

    /// Sets the ceiling to exactly `max` — raising as well as lowering.
    ///
    /// ⚠⚠ NOT A RELAXATION OF [`Pool::limit_to`]'s RULE, and the distinction is
    /// the whole reason this is a second method. `limit_to` answers *"the
    /// server said N"*, where going up is never justified. This answers *"we
    /// are using N of our own ceiling outside the pool"*, and when a watcher
    /// gives that use back the slot is ours again. Conflating them would let a
    /// server's advertisement be undone by our own accounting.
    ///
    /// ⚠ Floored at 1 like [`Pool::new`]: a pool with no slots is an account
    /// that never syncs, and `PoolError::Exhausted` is explicitly not counted
    /// by the breaker, so nothing would ever report it.
    pub fn set_max(&mut self, max: usize) {
        self.configured = max.max(1);
        self.apply();
    }

    /// A server refused a connection because of ITS limit. Lower ours by one.
    ///
    /// Returns the new effective ceiling.
    ///
    /// ⚠⚠ CALL THIS ONLY FROM THE LOGIN PATH. RFC 5530's `[LIMIT]` means "an
    /// implementation limit of some kind" — on a `LOGIN` that can only be
    /// connections, but elsewhere it might be flags per message, and reacting
    /// to that by shrinking the pool would be a reaction firing on the wrong
    /// evidence. The scoping is the caller's because only the caller knows
    /// where the refusal happened.
    ///
    /// ⚠ ONE AT A TIME, FLOOR 1, rather than halving or clamping to the
    /// in-use count. It converges on the server's real ceiling over a few
    /// refusals and cannot overshoot to uselessness in a single step; the
    /// in-use count at the moment of refusal may include connections the
    /// server has already dropped.
    ///
    /// ⚠ Measured against Dovecot 2.4.4, which answers
    /// `a2 NO [LIMIT] Maximum number of connections from user+IP exceeded`
    /// and refuses the NEW connection rather than dropping the oldest — see
    /// `docs/spike/dovecot-limit-2026-08-29-s24.log`.
    pub fn note_connection_limit(&mut self) -> usize {
        let next = self.max.saturating_sub(1).max(1);
        self.server_limit = Some(match self.server_limit {
            Some(prev) => prev.min(next),
            None => next,
        });
        self.apply();
        self.max
    }

    /// What a server has told us it allows, if one has.
    pub fn server_limit(&self) -> Option<usize> {
        self.server_limit
    }

    /// Recompute the effective ceiling and evict down to it.
    fn apply(&mut self) {
        self.max = match self.server_limit {
            Some(l) => self.configured.min(l),
            None => self.configured,
        }
        .max(1);
        // ⚠ Evicts only what RESTS. A checked-out connection is somebody's
        // lease and shrinking the ceiling cannot take it back — the count
        // returns under the new ceiling as leases end.
        while self.resting.len() + self.checked_out() > self.max {
            if self.resting.pop().is_none() {
                break;
            }
        }
    }

    pub fn max(&self) -> usize {
        self.max
    }

    pub fn checked_out(&self) -> usize {
        self.out.load(Ordering::SeqCst)
    }

    pub fn resting(&self) -> usize {
        self.resting.len()
    }

    /// Closes connections that have rested longer than the idle timeout.
    ///
    /// ⚠ Called by the owner on its own schedule rather than from `take`: a
    /// pool that only expires on demand keeps sockets open for hours on an
    /// account nobody is touching, which is exactly what the timeout is for.
    pub fn sweep(&mut self, now: Instant) -> usize {
        let before = self.resting.len();
        self.resting
            .retain(|r| now.duration_since(r.since) < self.idle_timeout);
        before - self.resting.len()
    }

    /// Takes a live connection, opening one if needed.
    ///
    /// `open` is injected so this module needs no transport; `alive` is the
    /// `NOOP` liveness check, injected for the same reason.
    ///
    /// ⚠⚠ THE ORDER MATTERS: expire, then liveness-check, then open. Handing
    /// out a rested connection without the check is the downgrade this module's
    /// header describes, and checking before expiring would spend a round trip
    /// on connections that are about to be dropped anyway.
    pub fn take<E>(
        &mut self,
        use_: Use,
        now: Instant,
        alive: &mut dyn FnMut(&mut C) -> bool,
        open: &mut dyn FnMut() -> Result<C, E>,
    ) -> Result<(Lease<C>, Origin), TakeError<E>> {
        self.sweep(now);

        let mut replaced = false;
        while let Some(mut r) = self.resting.pop() {
            if alive(&mut r.conn) {
                self.out.fetch_add(1, Ordering::SeqCst);
                return Ok((
                    self.lease(r.conn),
                    if replaced {
                        Origin::ReplacedDead
                    } else {
                        Origin::Reused
                    },
                ));
            }
            // ⚠ Dropped, not returned to the pool. A connection that failed
            // NOOP is fatal by rule 3 and putting it back would hand the next
            // caller the same dead socket.
            replaced = true;
        }

        // ⚠⚠ The reserved slot: an interactive use may exceed `max` by exactly
        // one, so a user action never queues behind a backfill. Background uses
        // are refused instead — refusing is honest, and the caller retries on
        // the next tick rather than opening an unbounded number of sockets.
        let ceiling = match use_ {
            Use::Interactive => self.max + 1,
            Use::Background => self.max,
        };
        let out_now = self.checked_out();
        if out_now >= ceiling {
            return Err(TakeError::Pool(PoolError::Exhausted {
                max: self.max,
                out: out_now,
            }));
        }

        let conn = open().map_err(TakeError::Open)?;
        self.out.fetch_add(1, Ordering::SeqCst);
        Ok((
            self.lease(conn),
            if replaced {
                Origin::ReplacedDead
            } else {
                Origin::Opened
            },
        ))
    }

    /// Returns a connection that finished cleanly.
    ///
    /// ⚠⚠ ONLY EVER CALL THIS ON A CONNECTION THAT DID NOT ERROR. `lm-imap`'s
    /// rule 3 makes every protocol error fatal to the connection, so returning
    /// one that failed mid-pass would poison the pool with a socket guaranteed
    /// to fail the next caller — and the next caller would report it as a
    /// failure of whatever it was trying to do.
    pub fn give_back(&mut self, mut lease: Lease<C>, now: Instant) {
        let conn = lease
            .conn
            .take()
            .expect("a lease always holds its connection");
        // ⚠ The slot is released by `Lease::drop` at the end of this function,
        // not here — one place decrements, so the two can never disagree.
        drop(lease);
        // ⚠ A connection returned when the pool is already full is CLOSED, not
        // stored. `limit_to` can lower `max` under us while connections are
        // out, and growing past the ceiling on the way back would let a
        // server's advertised limit be quietly exceeded.
        if self.resting.len() + self.checked_out() < self.max {
            self.resting.push(Resting { conn, since: now });
        }
    }

    /// Builds a lease sharing this pool's outstanding count.
    ///
    /// ⚠⚠ THERE IS NO `discard`. Dropping a [`Lease`] releases the slot and
    /// closes the connection, so the error path needs no cooperation from the
    /// caller at all — which is the point: the previous shape required an
    /// explicit `discard()` on every `?`, and one missed call leaked a slot
    /// until the pool was permanently exhausted.
    fn lease(&self, conn: C) -> Lease<C> {
        Lease {
            conn: Some(conn),
            out: Arc::clone(&self.out),
        }
    }

    /// Closes everything resting — 04 §2.5's `PrepareForSleep`.
    ///
    /// ⚠ Connections currently OUT are not touched: their owners are mid-pass
    /// and will `discard` or `give_back` themselves. What this prevents is
    /// resuming from suspend onto a pool full of sockets the kernel closed
    /// while the machine was asleep.
    pub fn close_all(&mut self) -> usize {
        let n = self.resting.len();
        self.resting.clear();
        n
    }
}

/// A take failed either because the pool refused, or because opening did.
#[derive(Debug)]
pub enum TakeError<E> {
    Pool(PoolError),
    Open(E),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection that can be made to fail its liveness check on demand —
    /// the case a live server will not reproduce to order.
    #[derive(Debug, PartialEq, Eq)]
    struct Fake {
        id: u32,
        live: bool,
    }

    fn pool() -> Pool<Fake> {
        Pool::new(2)
    }

    fn opener(next: &mut u32) -> impl FnMut() -> Result<Fake, ()> + '_ {
        move || {
            *next += 1;
            Ok(Fake {
                id: *next,
                live: true,
            })
        }
    }

    #[test]
    fn a_returned_connection_is_reused_rather_than_reopened() {
        let mut p = pool();
        let t0 = Instant::now();
        let mut n = 0;
        let (c, o) = p
            .take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
            .expect("take");
        assert_eq!(o, Origin::Opened);
        p.give_back(c, t0);

        let (mut c, o) = p
            .take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
            .expect("take");
        assert_eq!(o, Origin::Reused, "a live rested connection was not reused");
        assert_eq!(c.get_mut().id, 1, "a different connection came back");
        assert_eq!(n, 1, "opened a second connection when one was resting");
    }

    /// ⚠⚠ THE PROPERTY THE WHOLE MODULE EXISTS FOR. A rested connection the
    /// server has dropped must never be handed out: rule 3 makes the resulting
    /// error fatal to the pass, so a pool without this is worse than no pool.
    #[test]
    fn a_dead_rested_connection_is_replaced_not_handed_out() {
        let mut p = pool();
        let t0 = Instant::now();
        let mut n = 0;
        let (mut c, _) = p
            .take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
            .expect("take");
        c.get_mut().live = false;
        p.give_back(c, t0);

        let (mut c, o) = p
            .take(Use::Background, t0, &mut |f| f.live, &mut opener(&mut n))
            .expect("take");
        assert_eq!(o, Origin::ReplacedDead, "a dead connection was handed out");
        assert!(c.get_mut().live);
        assert_eq!(c.get_mut().id, 2, "the dead connection was reused");
        assert_eq!(p.resting(), 0);
    }

    #[test]
    fn a_connection_rested_past_the_timeout_is_closed() {
        let mut p = pool();
        let t0 = Instant::now();
        let mut n = 0;
        let (c, _) = p
            .take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
            .expect("take");
        p.give_back(c, t0);
        assert_eq!(p.resting(), 1);

        let later = t0 + IDLE_TIMEOUT + Duration::from_secs(1);
        let (_, o) = p
            .take(Use::Background, later, &mut |_| true, &mut opener(&mut n))
            .expect("take");
        assert_eq!(o, Origin::Opened, "an expired connection was reused");
    }

    /// ⚠⚠ 04 §2.1's reserved slot: "so a user action never queues behind a
    /// backfill". A background use is refused at `max`; an interactive one gets
    /// exactly one more.
    #[test]
    fn an_interactive_use_gets_the_reserved_slot_and_background_does_not() {
        let mut p = pool(); // max 2
        let t0 = Instant::now();
        let mut n = 0;
        let mut held = Vec::new();
        for _ in 0..2 {
            let (c, _) = p
                .take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
                .expect("take");
            held.push(c);
        }

        let refused = p.take(Use::Background, t0, &mut |_| true, &mut opener(&mut n));
        assert!(
            matches!(
                refused,
                Err(TakeError::Pool(PoolError::Exhausted { max: 2, out: 2 }))
            ),
            "a background use took the reserved slot"
        );

        // ⚠ BOUND, not `_`. `let (_, o) = ...` drops the lease immediately and
        // hands the slot straight back, so the next assertion would be testing
        // a pool with a free slot — the test passing for the wrong reason.
        // Caught by this test failing when leases gained a Drop.
        let reserved = p
            .take(Use::Interactive, t0, &mut |_| true, &mut opener(&mut n))
            .expect("the reserved slot must be available to a user action");
        assert_eq!(reserved.1, Origin::Opened);

        // ⚠ And exactly one: a second interactive use is refused too.
        let refused = p.take(Use::Interactive, t0, &mut |_| true, &mut opener(&mut n));
        assert!(
            matches!(refused, Err(TakeError::Pool(PoolError::Exhausted { .. }))),
            "the reserved slot is one, not unlimited"
        );
        drop(reserved);
        drop(held);
    }

    /// ⚠⚠ Gmail's limit is 15 and it drops the OLDEST connection when exceeded
    /// — silently killing whatever an IDLE loop is sitting on. The
    /// advertisement can only ever tighten our ceiling.
    #[test]
    fn an_advertised_limit_lowers_the_ceiling_and_never_raises_it() {
        let mut p = Pool::<Fake>::new(4);
        p.limit_to(2);
        assert_eq!(p.max(), 2);
        p.limit_to(50);
        assert_eq!(p.max(), 2, "an advertised limit raised our ceiling");
        p.limit_to(0);
        assert_eq!(p.max(), 2, "a nonsense advertisement was obeyed");
    }

    /// ⚠⚠ THE HALF `limit_to` CANNOT DO, and the reason `set_max` exists. A
    /// watcher's reservation ends when the watcher does, and the slot has to be
    /// usable again — `limit_to` only ever lowers, on purpose.
    #[test]
    fn set_max_raises_as_well_as_lowers() {
        let mut p = Pool::<Fake>::new(4);
        p.set_max(3);
        assert_eq!(p.max(), 3);
        p.set_max(4);
        assert_eq!(
            p.max(),
            4,
            "a reservation ended and the slot did not come back"
        );
    }

    /// ⚠ THE CONTROL FOR THE ONE ABOVE. Adding a raising setter must not have
    /// turned the server-advertisement path into one — those are different
    /// facts and only one of them may ever raise.
    #[test]
    fn set_max_did_not_teach_limit_to_how_to_raise() {
        let mut p = Pool::<Fake>::new(4);
        p.limit_to(2);
        p.limit_to(50);
        assert_eq!(p.max(), 2, "an advertised limit raised our ceiling");
    }

    /// 04 §2.1's reactive path: one refusal costs one connection, floored at 1.
    #[test]
    fn a_connection_limit_lowers_the_ceiling_by_one_and_floors_at_one() {
        let mut p = Pool::<Fake>::new(4);
        assert_eq!(p.server_limit(), None, "nothing learned before a refusal");
        assert_eq!(p.note_connection_limit(), 3);
        assert_eq!(p.note_connection_limit(), 2);
        assert_eq!(p.note_connection_limit(), 1);
        // ⚠ Floored, not zero. A pool that can hand nothing out presents as an
        // account that never syncs — a worse failure than the one being fixed.
        assert_eq!(p.note_connection_limit(), 1, "floor breached");
        assert_eq!(p.max(), 1);
    }

    /// ⚠⚠ THE PROPERTY THE SPLIT EXISTS FOR, AND THE ONE A SINGLE FIELD WOULD
    /// HAVE FAILED SILENTLY. `sync_engine` calls `set_max(ceiling)` on EVERY
    /// pass. Before `server_limit` was a separate fact, a reactive limit lived
    /// in the same field and was overwritten on the next tick — a caller that
    /// provably altered nothing while making the rule look implemented.
    /// ❗ `sync_engine.rs` predicted this in a comment before any such caller
    /// existed: *"A future caller of `limit_to` would be overwritten here."*
    #[test]
    fn a_server_limit_survives_the_per_pass_set_max() {
        let mut p = Pool::<Fake>::new(4);
        p.note_connection_limit(); // server says 3
        assert_eq!(p.max(), 3);
        // the next pass recomputes the configured ceiling, exactly as
        // sync_engine does — and must NOT undo what the server told us
        p.set_max(4);
        assert_eq!(
            p.max(),
            3,
            "the per-pass set_max clobbered the server limit"
        );
        p.set_max(4);
        p.set_max(4);
        assert_eq!(p.max(), 3, "it clobbered it on a later pass instead");
        assert_eq!(p.server_limit(), Some(3));
    }

    /// A tighter CONFIGURED ceiling still wins — the two are a minimum, not a
    /// precedence order. A watcher reservation must be able to shrink a pool
    /// that a server has already limited.
    #[test]
    fn the_configured_ceiling_still_applies_under_a_server_limit() {
        let mut p = Pool::<Fake>::new(4);
        p.note_connection_limit(); // server says 3
        p.set_max(2); // a watcher took a slot
        assert_eq!(p.max(), 2, "the tighter of the two must win");
        p.set_max(4); // reservation ended
        assert_eq!(p.max(), 3, "and it widens only back to the server limit");
    }

    /// ⚠ NEVER WIDENS, matching `limit_to`'s rule. A refusal seen when the
    /// ceiling was already low must not raise it later.
    #[test]
    fn a_server_limit_never_widens() {
        let mut p = Pool::<Fake>::new(4);
        p.set_max(2);
        p.note_connection_limit(); // learned: 1
        assert_eq!(p.server_limit(), Some(1));
        p.set_max(4); // the reservation ended and the ceiling went back up
        assert_eq!(p.max(), 1, "a learned server limit was widened");
    }

    /// ⚠ `Pool::new` floors at 1 and so must this: a pool with no slots is an
    /// account that never syncs, reported by nothing.
    #[test]
    fn set_max_is_floored_at_one() {
        let mut p = Pool::<Fake>::new(4);
        p.set_max(0);
        assert_eq!(p.max(), 1);
    }

    /// ⚠⚠ THE LEAK THIS SHAPE EXISTS TO PREVENT. A connection that errored is
    /// simply DROPPED — no cooperation from the caller — and the slot comes
    /// back. The previous design needed an explicit `discard()` on every `?`,
    /// and one missed call leaked a slot until the pool was exhausted for good.
    #[test]
    fn dropping_a_lease_frees_the_slot_and_does_not_pool_the_connection() {
        let mut p = pool();
        let t0 = Instant::now();
        let mut n = 0;
        {
            let (_c, _) = p
                .take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
                .expect("take");
            assert_eq!(p.checked_out(), 1);
        } // <- the error path: the lease just goes out of scope
        assert_eq!(p.checked_out(), 0, "a dropped lease leaked its slot");
        assert_eq!(p.resting(), 0, "an errored connection was pooled");
    }

    /// ⚠ And it holds across MANY failures, which is the case that actually
    /// bit: a pool that loses one slot per failed pass is fine for an hour and
    /// dead by the afternoon.
    #[test]
    fn repeated_failures_do_not_exhaust_the_pool() {
        let mut p = pool();
        let t0 = Instant::now();
        let mut n = 0;
        for _ in 0..50 {
            let _ = p
                .take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
                .expect("take");
        }
        assert_eq!(p.checked_out(), 0, "slots leaked across 50 failures");
        p.take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
            .expect("the pool refused after 50 dropped leases");
    }

    /// 04 §2.5's suspend. ⚠ Only the resting ones — their owners return the
    /// rest themselves.
    #[test]
    fn close_all_drops_resting_connections_but_not_checked_out_ones() {
        let mut p = pool();
        let t0 = Instant::now();
        let mut n = 0;
        let (a, _) = p
            .take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
            .expect("take");
        let (b, _) = p
            .take(Use::Background, t0, &mut |_| true, &mut opener(&mut n))
            .expect("take");
        p.give_back(a, t0);
        assert_eq!(p.close_all(), 1);
        assert_eq!(p.resting(), 0);
        assert_eq!(p.checked_out(), 1, "close_all touched a checked-out slot");
        p.give_back(b, t0);
    }
}
