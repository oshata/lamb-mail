//! The sync engine's loop — [02 §3](../../../docs/02-architecture.md#3-crate-layout)'s
//! engine, joining [`crate::schedule`]'s decisions to [`crate::driver`]'s work.
//!
//! [`crate::schedule::next_job`] decides *what to sync next*. [`crate::driver`]
//! *does* a pass. Between session 10 and this module nothing joined them: the
//! breaker computed a backoff and no code ever slept on it, and the periodic
//! interval in `sync_policy` was a number nothing read. This is the join, and
//! it is where cancellation and shutdown live — which is why the driver
//! deliberately does not own it.
//!
//! # ⚠⚠ This wants its own OS thread. Not tokio, not `spawn_blocking`.
//!
//! Session 11 found three separate panics waiting in a `#[tauri::command]`, and
//! every one of them is on this loop's path: a blocking IMAP read starves a
//! tokio worker, `lm-secrets`' keyring does `block_on`, and
//! `lm_store::Writer::write_blocking` panics inside a runtime **by design**.
//! `spawn_blocking` is not a refuge either — its pool is process-wide with an
//! unbounded queue, so parking a loop that lives as long as the application in
//! one of its threads is a thread taken out of circulation forever.
//!
//! Everything here is therefore synchronous and runtime-free: the wait is
//! [`Ticker::wait`], which the production implementation serves with
//! [`std::sync::mpsc::Receiver::recv_timeout`].
//!
//! # ⚠⚠ Time and the command channel are ONE trait, deliberately
//!
//! [`Ticker`] supplies both `now()` and the blocking wait. Splitting them reads
//! tidier and does not work: a virtual clock paired with a real sleep tests
//! nothing, because the fifteen-minute backoff then takes fifteen minutes. They
//! have to move together or neither is testable. Bundling them is what lets
//! `the_backoff_ladder_is_02_8s` assert 30 s → 1 m → 5 m → 15 m in
//! microseconds, and what lets a cancellation be delivered mid-wait.
//!
//! # ⚠⚠ One queue PER ACCOUNT, and this is a correctness rule
//!
//! [`crate::schedule::Queue::pop`] takes the global minimum over every job it
//! holds, while [`crate::schedule::next_job`] checks *one* account's breaker
//! before it looks at the queue at all. Share a queue between accounts and the
//! pairing comes apart both ways: account 1's breaker authorises account 2's
//! job, and an account in a fifteen-minute backoff blocks the head of the queue
//! for every other account behind it. Per-account queues are what make the
//! breaker mean what 02 §8 says it means.
//!
//! # ⚠ A token is spent when a job is returned, so the account is chosen first
//!
//! `next_job` calls `TokenBucket::take` on the way out. Polling every account
//! and using one answer would therefore spend a token on each account whose job
//! was discarded — a rate limiter that throttles hardest when it has least to
//! do. So [`Engine`] picks the account by *peeking* — `Breaker::wait_for` is
//! `&self` and `TokenBucket::wait_for` only refills — and then calls `next_job`
//! exactly once, on the winner.
//!
//! # What this module does not reach
//!
//! ⚠⚠ **THIS LIST WAS GREP-VERIFIED WHEN WRITTEN AND WENT STALE ONE SESSION
//! LATER. CORRECTED 2026-08-27, IN PLACE, BECAUSE THE MECHANISM IS THE POINT.**
//! It read: *"Verified by `grep` rather than asserted from memory, because a
//! 'none of that is here' line nine lines above the thing it denies is how four
//! stale module headers got written in this crate."*
//!
//! That was true. HANDOFF records the greps being run (session 17): no caller of
//! `ImapConnection::idle`, no `PrepareForSleep`, no `Priority::Outbound`
//! producer, no backfill producer, no `tokio`/`async` here. **Session 18 then
//! built `PrepareForSleep`**, and nobody re-ran the grep.
//!
//! ❗ So the lesson is not that the author was careless — they were careful
//! enough to write down that they had checked. It is that **a grep is a
//! measurement with a timestamp, and recording that you ran one does not keep
//! it true.** An absence-claim needs a re-check trigger, not a one-time
//! verification. That is the same reason `harness-staleness.sh` exists.
//!
//! ⚠ Note which claims survived: two of the four below are still correct,
//! re-grepped 2026-08-27. The list is not uniformly rotten — it rotted exactly
//! where the tree moved, which is what makes this class unspottable by reading.
//!
//! - **No IDLE loop — STILL TRUE, BUT ITS STATED REASON EXPIRED 2026-08-26.**
//!   ⚠ The claim said: *"IDLE needs the connection to outlive the pass and
//!   [`crate::driver::run_pass`] opens and closes one per call. That is 04
//!   §2.1's connection pool, not a flag on this loop."*
//!   **The pool landed** — [`crate::pool`], wired through
//!   [`crate::driver::run_pass_pooled`], called from `lm-app`'s `sync_engine`.
//!   The absence is real: `grep -rn '\.idle('` over `crates/` and `apps/`
//!   returns exactly one hit, and it is `Engine::queue_is_idle`'s doc comment
//!   below explaining why it is not named `idle`. Zero call sites.
//!   ❗ Same shape as the `account_status` comment corrected in `b2dae60`: the
//!   CONCLUSION right and the REASON dead. That is the dangerous one, because a
//!   reader who greps for the named blocker finds it gone and stops there.
//!   ⚠ What actually stands in the way now is not written down elsewhere: the
//!   pool is a plain field on the Runner (`sync_engine.rs`), behind no lock, so
//!   a watcher thread cannot lease from it. Decided 2026-08-27: the watcher will
//!   own a connection OUTSIDE the pool. NOT YET BUILT — this is the plan of
//!   record, not a description of the code.
//! - **`login1` sleep/wake — THIS CLAIM IS FALSE AND WAS FALSE FOR A SESSION.**
//!   ⚠⚠ It read: *"04 §2.5 wants `PrepareForSleep` to tear connections down and
//!   rebuild on resume. It arrives with the connection ownership above, since
//!   there is nothing yet to tear down."*
//!   [`Command::CloseIdleConnections`] is declared ~50 lines below this line and
//!   handled in `Engine::handle`; `lm-app`'s `sleep.rs` is its producer; and
//!   `packaging/sleep-live.sh` proves it **8/0 against the real logind**.
//!   ❗ A denial contradicted inside its own file, under a header claiming it had
//!   been grep-verified. Nothing detected it, because nothing re-asks.
//!   ⚠ Still open, and NOT what this bullet claimed: `Pool::close_all` closes
//!   only RESTING connections, on the stated ground that checked-out ones are
//!   "mid-pass and will give_back themselves". An IDLE watcher holding a lease
//!   for 29 minutes breaks that reasoning — so a watcher must be cancelled
//!   BEFORE `close_all` is meaningful. See the ownership note above.
//! - ~~**No `Priority::Outbound` source.**~~ ✅ **FALSE FROM 2026-09-04, and
//!   this bullet is corrected rather than deleted** — a "deliberately not done"
//!   note that outlives the work is the stale absence-claim this tree keeps
//!   catching. 02 §8's write queue exists (`lm_store::operations`), the six
//!   IMAP senders exist, and [`Command::Outbound`] has a producer in `lm-app`.
//!   ⚠ The engine still does not touch the queue and cannot: `lm-store` is a
//!   `[dev-dependencies]` entry here, so the drain lives behind
//!   `driver::run_pass_pooled`'s outbound seam and runs on the pass's own
//!   connection.
//! - **No backfill source.** Same shape: [`Priority::Backfill`] is withheld
//!   correctly by the idle rule below and nothing enqueues one yet.
//!
//! ⚠⚠ **RE-GREPPED 2026-08-27, AGAIN 2026-09-03, AND AGAIN 2026-09-04 — WHEN
//! THE OUTBOUND HALF STOPPED BEING TRUE.** `Priority::Backfill` still has no
//! production producer; `Priority::Outbound` now does, and the bullet above is
//! struck through rather than removed so the change is visible to a reader who
//! remembers the old claim. `tokio`/`async` in this file remains
//! comment-only. ⚠ **Stamped with the date deliberately** — an absence-claim
//! without one is indistinguishable from an absence-claim nobody has re-checked
//! since it was written, which is exactly how the two corrected above rotted.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::schedule::{next_job, Blocked, Breaker, BreakerState, Priority, Queue, Target};
use crate::schedule::{Job, TokenBucket};

/// What the engine is told to do from outside the loop.
///
/// ⚠ Delivered over [`std::sync::mpsc`], not tokio's channel: the engine thread
/// must not require a runtime, and `recv_timeout` is exactly the "sleep until
/// the next deadline, but wake now if something happens" primitive the loop
/// needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// 02 §8's **Interactive**: a user opened a mailbox or hit refresh.
    Refresh(Target),
    /// 02 §8's **Push**: IDLE or JMAP push said something changed.
    ///
    /// ⚠ No producer yet — see the module docs. The variant exists because the
    /// priority does, and adding it later would change this enum for callers.
    Push(Target),
    /// 02 §8's **Outbound**: the write queue has work for this target.
    ///
    /// ✅ **This one HAS a producer, from 2026-09-04** — `lm-app` sends it when
    /// an IMAP operation is queued. ⚠ The engine does not drain the queue
    /// itself and cannot: `lm-store` is a `[dev-dependencies]` entry of this
    /// crate, so `lm_store::operations` is invisible here. What this command
    /// does is get a pass scheduled promptly at the right priority; the drain
    /// happens inside `driver::run_pass_pooled`'s outbound seam, on the
    /// connection that pass already holds.
    Outbound(Target),
    /// Replace the set of accounts the engine polls.
    ///
    /// ⚠ Whole-set replacement rather than add/remove. An account deleted
    /// while the app runs has to stop being polled, and a diff-based API makes
    /// "stopped polling" the caller's job to remember to ask for.
    Configure(Vec<AccountPlan>),
    /// Close every connection resting in a pool — 04 §2.5's `PrepareForSleep`.
    ///
    /// ⚠⚠ **THIS IS NOT SHUTDOWN AND MUST NOT BECOME IT.** The engine keeps
    /// running, keeps its schedule and keeps its breaker state; only the idle
    /// sockets go. A machine that wakes from suspend should resume polling on
    /// the schedule it had, not need restarting.
    ///
    /// ⚠⚠ **DELIVERY IS PROMPT ONLY WHEN THE LOOP IS IDLE, AND THAT IS A REAL
    /// LIMITATION.** [`Engine::run`] drains this channel on the `Wait` arm and
    /// nowhere else, so a lid closed *during* a pass leaves this command queued
    /// until the pass ends — which can exceed logind's `InhibitDelayMaxSec`
    /// (5 s on the machine this was measured on). The producer must therefore
    /// treat the teardown as **best effort** and release its inhibitor on a
    /// deadline rather than on an acknowledgement it may never get.
    /// ⚠ That is survivable, not free: `Pool::take`'s `NOOP` catches whatever
    /// was missed on the next use, at the cost of a round trip — which is
    /// exactly the behaviour that existed before this command, so the worst
    /// case is no worse than today and the common case is better.
    CloseIdleConnections,
    /// Stop after the pass in flight — see [`Engine::stop_flag`].
    Shutdown,
}

/// The `mailbox_id` of a target that means "this account's whole watched set".
///
/// # ⚠⚠ Why a job is currently an ACCOUNT and not a mailbox
///
/// 02 §8's priorities are written about mailboxes — *"a user opened a
/// mailbox"* — and [`Target`] is shaped for that. But
/// [`crate::driver::run_pass`] opens **one connection per call** and there is
/// no connection pool (04 §2.1), so a job per mailbox means a fresh TCP
/// handshake, TLS handshake, `LOGIN` and `LIST` for **every folder, every
/// poll**. Against a real provider that is not merely wasteful — it is the
/// shape of traffic that gets an account rate-limited or locked out.
///
/// ⚠⚠ **"UNTIL THE POOL EXISTS" EXPIRED ON 2026-08-26. CORRECTED IN PLACE.**
/// The paragraph above still describes the reasoning accurately as of the day it
/// was written, and it is kept for that reason — but **the pool now exists**
/// ([`crate::pool`], wired through [`crate::driver::run_pass_pooled`]), so the
/// justification below is no longer the live one.
///
/// So — for now, and no longer because it is forced — the caller enqueues one
/// target per account with this sentinel and `run_pass` covers the account's
/// whole watched set on one connection. ⚠ Row ids in `mailboxes` are
/// `INTEGER PRIMARY KEY`, so they begin at 1 and **0 cannot collide with a real
/// mailbox**.
///
/// ❗ **What this means for whoever reads this next:** mailbox-level jobs are
/// now a CHOICE that nobody has made, not a blocked capability. 02 §8's mailbox
/// priority became available the day the pool landed and has been unavailable
/// since only because this key was never revisited. ⚠ Do not read the paragraph
/// above as a reason it cannot be done — that reason is dead.
///
/// ⚠ The cost, stated: mailbox-level priority is unavailable while this is how
/// jobs are keyed. Opening a mailbox can raise the whole account's pass to
/// `Interactive`, not just that folder.
pub const WHOLE_ACCOUNT: i64 = 0;

/// How one account is polled. Supplied by the caller, which is the only side
/// that may read the store.
///
/// ⚠ `targets` are mailbox rows, already resolved. The engine does no store
/// access at all: it is the same split [`crate::schedule`] took, for the same
/// reason — a decision that can only be exercised by standing up a database is
/// a decision nobody tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountPlan {
    pub account_id: i64,
    /// 06 §3.1's `sync_policy.interval_secs`.
    pub interval: Duration,
    pub targets: Vec<Target>,
}

/// The rate limit applied per account — 02 §8's token bucket.
///
/// ⚠ Plausible defaults, not measured ones, and named as such: no provider
/// throttle has been observed from this code yet. `lm-imap`'s `Limits` carry
/// the same caveat.
#[derive(Debug, Clone, Copy)]
pub struct Rate {
    pub burst: u32,
    pub per_second: f64,
}

impl Default for Rate {
    fn default() -> Self {
        Rate {
            burst: 5,
            per_second: 0.5,
        }
    }
}

/// What one pass reported back. Deliberately not [`crate::driver::PassOutcome`]:
/// the engine must be drivable by a test that has no store, no server and no
/// `lm-blob`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassReport {
    pub target: Target,
    pub stored: usize,
    /// 04 §2.3 step 2 refused this mailbox — see
    /// `PassStatus::RefusedUidValidityChange`.
    ///
    /// ⚠⚠ **Not a breaker failure.** The server did nothing wrong and it will
    /// refuse again in fifteen minutes; counting it would put a working account
    /// into a backoff for a condition a backoff cannot clear. It is counted and
    /// surfaced instead.
    pub refused: bool,
}

/// Why a pass did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub detail: String,
    /// Whether 02 §8's breaker should count this.
    ///
    /// ⚠ Set from [`crate::driver::DriverError::is_server_fault`] by the
    /// production runner. It is a field rather than a re-derivation here so
    /// that the rule lives in one place: a missing credential must not trip a
    /// breaker, and neither must an unimplemented feature.
    pub server_fault: bool,
}

/// Whatever actually performs a pass.
///
/// # Why a trait
///
/// The loop's rules — backoff, coalescing, the idle gate, cancellation — are
/// the part that is easy to get quietly wrong and impossible to exercise
/// against a real server without waiting out a fifteen-minute backoff. A trait
/// here is what lets every one of them be a unit test.
///
/// ⚠ The cost, stated: a test double proves the engine's *use* of a pass, never
/// that a pass works. That is `packaging/sync-live.sh`'s job and it remains the
/// only evidence for the real one — the same trade [`crate::driver::Credentials`]
/// documents.
pub trait PassRunner {
    fn run(&mut self, target: Target, cancelled: &dyn Fn() -> bool) -> Result<PassReport, Fault>;

    /// Close everything resting in this runner's pools — 04 §2.5.
    ///
    /// Returns how many were closed, for the implementor's own reporting.
    ///
    /// ⚠⚠ **REQUIRED, WITH NO DEFAULT, ON PURPOSE.** A defaulted `{ 0 }` would
    /// let a `PassRunner` that owns pools silently do nothing on suspend, and
    /// the symptom — sockets that look alive after a resume — is invisible
    /// until something is written to one. Making it required forces every
    /// implementor to state whether it has anything to close, which for the
    /// test runners in this file is an honest `0`.
    ///
    /// ⚠ Only RESTING connections. One checked out is mid-pass and belongs to
    /// its `Lease`; see `crate::pool::Pool::close_all`.
    fn close_idle_connections(&mut self) -> usize;
}

/// 06 §5's housekeeping, run BETWEEN passes.
///
/// ⚠⚠ **THIS LIVES ON THE ENGINE LOOP BECAUSE OF ONE CLAUSE IN THE SPEC.**
/// 06 §5 ends *"…runs on a schedule when the app is idle and the free-page
/// count exceeds 10% of the database, **never during active sync**"*. A
/// maintenance thread of its own cannot honour that: it has no way to know
/// whether a pass is in flight, and asking would be a second copy of this
/// loop's state. Here the guarantee is structural rather than cooperative —
/// this is the thread that runs passes, so a pass and a sweep cannot overlap,
/// and it is called only on the arm where the loop has nothing to do.
///
/// ⚠ The consequence, stated rather than discovered: an engine that never goes
/// idle never sweeps. That is what 06 §5 asks for. It also means the sweep is
/// **not** a guaranteed-progress mechanism, so nothing that must happen may be
/// put behind it.
///
/// ⚠ Returns nothing. What a sweep did is the implementor's to report — the
/// engine has no business summarising a retention pass in `Stats`, and a
/// counter here would be a second place for the numbers to be wrong.
pub trait Maintenance {
    /// How long to wait before this should next be called.
    ///
    /// ⚠ Asked of the implementor rather than configured here, because the two
    /// sweeps behind it have different natural periods and neither is the
    /// engine's business. Returning a very long duration is how an
    /// implementation opts out.
    fn interval(&self) -> Duration;

    /// Do the work. Called on the engine thread, with no pass in flight.
    fn run(&mut self);
}

/// A [`Maintenance`] that does nothing.
///
/// ⚠ For callers that genuinely have no housekeeping — the live harnesses and
/// `--sync-once` — rather than making the parameter an `Option`. An `Option`
/// would put the "is there any?" branch inside the loop, where it reads as a
/// feature that can be off; this makes opting out an explicit act at the call
/// site, which is the same reason `lm_imap::connect` has no
/// `connect_unchecked`.
pub struct NoMaintenance;

impl Maintenance for NoMaintenance {
    fn interval(&self) -> Duration {
        // Far beyond any session. ⚠ Not `Duration::MAX`: the loop adds this to
        // an `Instant`, and `Instant + Duration::MAX` panics on overflow.
        Duration::from_secs(365 * 24 * 60 * 60)
    }
    fn run(&mut self) {}
}

/// 02 §5's `sync:progress` — where the loop says what it is doing.
///
/// # ⚠⚠ A trait, not an `Option<Box<dyn Fn>>`
///
/// The same argument [`NoMaintenance`] makes. An `Option` would put *"is anyone
/// listening?"* inside the loop, where it reads as a feature that can be off;
/// a trait makes opting out an explicit act at the call site. `--sync-once` and
/// the live harnesses pass [`NoProgress`], and the loop keeps one path.
///
/// ⚠ **The emitter is still installed late, and that is `lm-app`'s problem
/// rather than this one.** The engine thread starts before the application has
/// an `AppHandle` to emit through, so the production implementor drops events
/// until one exists. That window is real and is named in 02 §5 rather than
/// hidden here.
pub trait Progress {
    fn emit(&mut self, p: SyncProgress);
}

/// A [`Progress`] that discards. See [`NoMaintenance`] for the argument.
pub struct NoProgress;

impl Progress for NoProgress {
    fn emit(&mut self, _p: SyncProgress) {}
}

/// One `sync:progress` event — one account's pass, as 03 §223's sidebar needs
/// it.
///
/// ⚠⚠ **`mailbox_id`, not a mailbox NAME.** [`Target`] is two integers and the
/// engine never reads names; looking one up here would put a store read on the
/// loop thread purely to decorate an event, on the one thread whose whole
/// purpose is to be free for the next pass. The UI already renders the names.
/// Joining them is its side of the boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncProgress {
    pub account_id: i64,
    pub mailbox_id: i64,
    pub phase: Phase,
    /// 02 §8's breaker for this account, as it stands *after* `phase`.
    ///
    /// ⚠⚠ Carried on **every** event and not only on failures, because the
    /// sidebar renders a STATE and not a log. An account that recovers has to
    /// be told to stop showing a backoff, and a `Closed` that only ever arrives
    /// implicitly is a dot stuck on the last bad news it heard.
    pub breaker: BreakerState,
    /// The LOCAL breaker — faults on our side — as it stands *after* `phase`.
    ///
    /// ⚠⚠ **A SEPARATE FIELD AND NEVER FOLDED INTO `breaker`.** They are claims
    /// about opposite parties: `breaker` says the server is refusing us, this
    /// says we could not hold up our end — a keyring that would not open, a
    /// credential that will not refresh. A sidebar that showed one chip for
    /// both would send a user to check a server that is fine.
    ///
    /// ⚠ Carried on every event for the same reason `breaker` is: the sidebar
    /// renders a STATE, not a log, and an account that recovers has to be told
    /// to stop showing it.
    pub local: BreakerState,
}

/// How far a pass had got when the event was emitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// A pass is about to start.
    ///
    /// ⚠⚠ Emitted **before the network**, which is the only reason this type
    /// is worth having. A first sync can run for minutes; an event that arrived
    /// only at the end would leave the dot dark for exactly the period it
    /// exists to describe, and 03 §223's `syncing` state would still be
    /// unreachable.
    Started,
    /// The pass returned.
    ///
    /// ⚠ `refused` is 04 §2.3 step 2's refusal, which is deliberately **not**
    /// a failure — see [`PassReport::refused`]. Surfacing it as one would put a
    /// red dot on an account that is working.
    Finished { stored: usize, refused: bool },
    /// The pass did not happen.
    ///
    /// ⚠ `server_fault` is carried through rather than re-derived, for the
    /// reason [`Fault`] gives: the rule about what counts against a breaker
    /// lives in one place.
    Failed { detail: String, server_fault: bool },
}

/// The clock and the command channel, together — see the module docs for why
/// they are one trait.
pub trait Ticker {
    fn now(&self) -> Instant;

    /// Block for at most `at_most`, returning a command if one arrived first.
    ///
    /// ⚠ May return `None` early. The loop re-derives its decision from state
    /// on every iteration rather than assuming the full duration elapsed, so a
    /// spurious wake costs one cheap pass around the loop and nothing else.
    fn wait(&mut self, at_most: Duration) -> Option<Command>;
}

/// The production [`Ticker`]: a real clock and an mpsc receiver.
pub struct ChannelTicker {
    rx: mpsc::Receiver<Command>,
}

impl ChannelTicker {
    pub fn new(rx: mpsc::Receiver<Command>) -> Self {
        ChannelTicker { rx }
    }
}

impl Ticker for ChannelTicker {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait(&mut self, at_most: Duration) -> Option<Command> {
        // ⚠ A disconnected channel is not an error here: every sender being
        // gone means the application is going away, and the loop's own stop
        // flag is what ends it. Treating it as a shutdown would race with a
        // caller that drops a spare sender.
        self.rx.recv_timeout(at_most).ok()
    }
}

/// Per-account loop state.
#[derive(Debug)]
struct Runtime {
    queue: Queue,
    bucket: TokenBucket,
    breaker: Breaker,
    /// The SECOND breaker, for faults on our side of the connection.
    ///
    /// ⚠⚠ **THIS EXISTS BECAUSE `record`'s "the breaker is what stops this
    /// becoming a hot loop" WAS FALSE FOR HALF THE FAULTS.** A non-server fault
    /// deliberately does not touch `breaker` — `Fault::server_fault` says why —
    /// so a failed pass was requeued immediately with nothing to slow it. The
    /// only throttle left was the token bucket, and `Rate`'s default makes that
    /// **burst 5 then 0.5/s**. Measured on `packaging/sleep-live.sh`'s probe
    /// account, every run: **15 failures in 20 s** against a closed port with
    /// no keyring — which is exactly `5 + 0.5 × 20`, so the bucket was
    /// provably the only thing bounding it.
    /// ⚠ 10 §2.3 says a refresh failure *"does not retry into a lockout"*.
    /// 0.75 attempts a second is how a client gets itself locked out.
    ///
    /// ⚠ The same [`Breaker`] TYPE, deliberately: same 30 s → 1 m → 5 m → 15 m
    /// ladder, same three-consecutive-failures trip, both already tested. It is
    /// a separate INSTANCE and never the one `breaker_state` reports, because
    /// 02 §8's breaker is a statement about the SERVER and this is not.
    /// ⚠⚠ **NOT SURFACED ANYWHERE YET, and that is a known gap rather than a
    /// new one.** An account sitting in local backoff looks identical in the
    /// sidebar to one that is fine — the same hole HANDOFF records as
    /// *"every OTHER transient failure surfaces nowhere"*. This does not widen
    /// it (the account was already failing invisibly); it does mean the account
    /// is now invisibly QUIET rather than invisibly busy.
    local: Breaker,
    interval: Duration,
    targets: Vec<Target>,
    /// When a periodic round is next due for this account.
    next_due: Instant,
}

/// What a run of the loop did, for the caller to report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub passes: usize,
    pub stored: usize,
    pub failures: usize,
    pub refusals: usize,
    /// Times a job was ready but its account was in backoff or rate-limited.
    ///
    /// ⚠ **Always 0 today** — see `Engine::take`, whose branch cannot be
    /// reached while `choose` and `next_job` are handed the same `now`. Kept
    /// because the branch is kept; do not read a zero here as evidence that
    /// nothing was ever deferred.
    pub deferrals: usize,
}

/// The loop.
pub struct Engine {
    accounts: BTreeMap<i64, Runtime>,
    stop: Arc<AtomicBool>,
    rate: Rate,
    /// How long the loop waits when it has nothing scheduled at all.
    ///
    /// ⚠ A ceiling on the wait, not a poll interval: a command wakes the loop
    /// immediately. It exists so that an engine with no accounts configured
    /// still comes round occasionally rather than blocking forever on a channel
    /// nobody may ever use.
    idle_ceiling: Duration,
    /// When housekeeping is next allowed to run. `None` until the first
    /// iteration sets it from the [`Maintenance`] implementor's own interval.
    ///
    /// ⚠⚠ Deliberately NOT "due immediately". `configure` makes a new account's
    /// first poll due at once because an empty mailbox reads as broken sync;
    /// the opposite applies here. A sweep on the first idle moment after launch
    /// would run while the initial sync is still filling the store, which is
    /// the busiest the write path ever is and the least useful moment to
    /// collect anything.
    maintenance_due: Option<Instant>,
}

impl Engine {
    pub fn new(rate: Rate) -> Self {
        Engine {
            accounts: BTreeMap::new(),
            stop: Arc::new(AtomicBool::new(false)),
            rate,
            idle_ceiling: Duration::from_secs(60),
            maintenance_due: None,
        }
    }

    /// The flag that ends the loop and cancels the pass in flight.
    ///
    /// ⚠⚠ Handed out rather than kept private: 02 §4 makes cancellation
    /// structural, and the app's exit handler runs on a different thread from
    /// this loop. An `AtomicBool` is what both sides can hold.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    /// 02 §8's "state surfaced in the sidebar rather than hidden".
    pub fn breaker_state(&self, account_id: i64) -> BreakerState {
        self.accounts
            .get(&account_id)
            .map(|r| r.breaker.state())
            .unwrap_or(BreakerState::Closed)
    }

    /// The local breaker's state — see `Runtime::local`.
    ///
    /// ⚠ Deliberately a SECOND accessor rather than a tuple or a flag on
    /// `breaker_state`: every existing caller of that function means 02 §8's
    /// breaker, and widening its return type would make each of them decide
    /// something they never had to decide before.
    pub fn local_state(&self, account_id: i64) -> BreakerState {
        self.accounts
            .get(&account_id)
            .map(|r| r.local.state())
            .unwrap_or(BreakerState::Closed)
    }

    /// Replace the polled account set.
    ///
    /// ⚠ An account already present keeps its breaker, bucket and queue. A
    /// reconfiguration triggered by an unrelated account being added must not
    /// clear a backoff — that would turn "the user opened Settings" into "every
    /// failing account retries at once".
    pub fn configure(&mut self, plans: Vec<AccountPlan>, now: Instant) {
        let keep: Vec<i64> = plans.iter().map(|p| p.account_id).collect();
        self.accounts.retain(|id, _| keep.contains(id));
        for p in plans {
            match self.accounts.get_mut(&p.account_id) {
                Some(rt) => {
                    rt.interval = p.interval;
                    rt.targets = p.targets;
                }
                None => {
                    self.accounts.insert(
                        p.account_id,
                        Runtime {
                            queue: Queue::new(),
                            bucket: TokenBucket::new(self.rate.burst, self.rate.per_second, now),
                            local: Breaker::new(),
                            breaker: Breaker::new(),
                            interval: p.interval,
                            targets: p.targets,
                            // ⚠ Due immediately. A freshly configured account
                            // whose first poll was one interval away would show
                            // an empty mailbox for five minutes after setup,
                            // which reads exactly like sync being broken.
                            next_due: now,
                        },
                    );
                }
            }
        }
    }

    /// Push a job, at a priority, for whichever account owns the target.
    ///
    /// ⚠ Silently ignores a target whose account is not configured. That is the
    /// same skip-rather-than-invent rule `plan_mailbox` uses: an account can be
    /// removed while a refresh for it is in the channel, and materialising a
    /// runtime for it here would resurrect a deleted account.
    fn enqueue(&mut self, target: Target, priority: Priority) {
        if let Some(rt) = self.accounts.get_mut(&target.account_id) {
            rt.queue.push(target, priority);
        }
    }

    /// Enqueue a periodic round for every account whose interval has elapsed.
    fn enqueue_due(&mut self, now: Instant) {
        for rt in self.accounts.values_mut() {
            if now < rt.next_due {
                continue;
            }
            for t in &rt.targets {
                rt.queue.push(*t, Priority::Periodic);
            }
            // ⚠ `now + interval`, NOT `next_due + interval`. A loop that was
            // blocked for an hour would otherwise owe twelve rounds and fire
            // them back to back the moment it was released. An interval means
            // "at most this long between polls", not "this many polls".
            rt.next_due = now + rt.interval;
        }
    }

    /// 02 §8's "running only when the queue is otherwise idle".
    ///
    /// ⚠ Named `queue_is_idle` rather than `idle` on purpose. The module header
    /// tells a reader to verify "no IDLE loop" by grepping for `.idle(`, and a
    /// method called `idle` here answers that grep with a false hit — the check
    /// would look satisfied by the very thing it is meant to detect.
    ///
    /// ⚠ Computed across **every** account, not per account. Backfill for one
    /// account while another has an interactive fetch waiting is precisely the
    /// case the rule exists to prevent, and a per-account view cannot see it.
    fn queue_is_idle(&self) -> bool {
        !self
            .accounts
            .values()
            .flat_map(|rt| rt.queue.peek_all())
            .any(|j| j.priority != Priority::Backfill)
    }

    /// Which account should be asked for a job, and how long until something
    /// could run if none can.
    ///
    /// ⚠ Peek only — see the module docs on the token being spent by
    /// `next_job`. Nothing here mutates a bucket except `wait_for`'s refill,
    /// which takes no token.
    fn choose(&mut self, idle: bool, now: Instant) -> Choice {
        let mut best: Option<(i64, Priority, u64)> = None;
        let mut soonest: Option<Duration> = None;

        for (id, rt) in self.accounts.iter_mut() {
            // A blocked account still tells us when to come back.
            //
            // ⚠ BOTH breakers, and the local one first for the reason
            // `next_job` gives. ⚠⚠ Missing this loop would not have been a
            // compile error and would not have failed a `next_job` test: the
            // gate would hold, `take` would return `None` through the
            // `Blocked` arm, and the loop would spin on a wait computed
            // without it — busy-waiting instead of hot-looping, which is the
            // same defect wearing quieter clothes.
            if let Some(d) = rt.local.wait_for(now).or_else(|| rt.breaker.wait_for(now)) {
                if !rt.queue.is_empty() {
                    soonest = Some(soonest.map_or(d, |s: Duration| s.min(d)));
                }
                continue;
            }
            let Some(front) = rt
                .queue
                .peek_all()
                .into_iter()
                .filter(|j| idle || j.priority != Priority::Backfill)
                .min_by_key(|j| (j.priority, j.seq))
                .map(|j| (j.priority, j.seq))
            else {
                continue;
            };
            if let Some(d) = rt.bucket.wait_for(now) {
                soonest = Some(soonest.map_or(d, |s: Duration| s.min(d)));
                continue;
            }
            let better = match best {
                None => true,
                Some((_, p, s)) => (front.0, front.1) < (p, s),
            };
            if better {
                best = Some((*id, front.0, front.1));
            }
        }

        match best {
            Some((id, _, _)) => Choice::Ask(id),
            None => {
                // The next periodic round is also a reason to wake up.
                let until_due = self
                    .accounts
                    .values()
                    .map(|rt| rt.next_due.saturating_duration_since(now))
                    .min();
                // ⚠⚠ The ceiling is the FALLBACK, never a clamp. This read
                // `.min(self.idle_ceiling)` and that is a real defect the
                // ladder test caught: it capped every wait at 60 s, so a
                // fifteen-minute backoff became fifteen wake-ups that each
                // found the breaker still open and went straight back to
                // sleep. The loop looked like it was sleeping on 02 §8's
                // backoff and was sleeping on a constant — and nothing but an
                // assertion on the durations asked for could tell the two
                // apart, because both eventually retry at about the right time.
                let d = [soonest, until_due]
                    .into_iter()
                    .flatten()
                    .min()
                    .unwrap_or(self.idle_ceiling);
                Choice::Wait(d)
            }
        }
    }

    fn handle(&mut self, cmd: Command, now: Instant, runner: &mut dyn PassRunner) {
        match cmd {
            Command::Refresh(t) => self.enqueue(t, Priority::Interactive),
            Command::Push(t) => self.enqueue(t, Priority::Push),
            Command::Outbound(t) => self.enqueue(t, Priority::Outbound),
            Command::Configure(plans) => self.configure(plans, now),
            // ⚠ The count is the RUNNER's to report. The engine has no pools
            // and summarising someone else's teardown here would be a second
            // place for the number to be wrong — the same reasoning
            // `Maintenance` already states for the retention sweep.
            Command::CloseIdleConnections => {
                runner.close_idle_connections();
            }
            Command::Shutdown => self.stop.store(true, Ordering::SeqCst),
        }
    }

    /// Run until shutdown.
    ///
    /// ⚠⚠ The stop flag is checked **before** a pass is started and passed
    /// *into* it as `cancelled`. The driver checks it between mailboxes and not
    /// inside one, because a pass is one IMAP dialogue and abandoning it midway
    /// leaves the connection at an offset nothing can reason about. Shutdown is
    /// therefore "no new pass, and stop after the current mailbox" — bounded by
    /// one mailbox, not immediate, and that is the honest description.
    pub fn run(
        &mut self,
        ticker: &mut dyn Ticker,
        runner: &mut dyn PassRunner,
        maintenance: &mut dyn Maintenance,
        progress: &mut dyn Progress,
    ) -> Stats {
        let mut stats = Stats::default();

        while !self.stop.load(Ordering::SeqCst) {
            let now = ticker.now();
            self.enqueue_due(now);

            let idle = self.queue_is_idle();
            match self.choose(idle, now) {
                Choice::Wait(d) => {
                    // ⚠⚠ HERE AND NOWHERE ELSE. This is the only arm on which
                    // the loop has no pass to run, which is what makes 06 §5's
                    // "never during active sync" structural rather than a rule
                    // somebody has to remember.
                    let d = self.maintain(maintenance, now, d);
                    if let Some(cmd) = ticker.wait(d) {
                        let now = ticker.now();
                        self.handle(cmd, now, runner);
                    }
                }
                Choice::Ask(id) => {
                    let Some(job) = self.take(id, idle, now, &mut stats) else {
                        continue;
                    };
                    if self.stop.load(Ordering::SeqCst) {
                        // Put it back: a job popped and dropped on the way out
                        // is work the next launch has no record of needing.
                        self.enqueue(job.target, job.priority);
                        break;
                    }
                    // ⚠⚠ BEFORE the network, not after. This is the event
                    // that makes 03 §223's `syncing` dot mean anything: a
                    // first sync runs for minutes, and a UI told only on
                    // completion shows nothing at all for exactly that period.
                    progress.emit(SyncProgress {
                        account_id: id,
                        mailbox_id: job.target.mailbox_id,
                        phase: Phase::Started,
                        breaker: self.breaker_state(id),
                        local: self.local_state(id),
                    });
                    let stop = self.stop.clone();
                    let cancelled = move || stop.load(Ordering::SeqCst);
                    let result = runner.run(job.target, &cancelled);
                    let now = ticker.now();
                    self.record(id, job, result, now, &mut stats, progress);
                }
            }
        }
        stats
    }

    /// Run housekeeping if it is due, and clamp the wait so the next slot is
    /// not slept through.
    ///
    /// ⚠⚠ The clamp is the part that is easy to leave out and it is what makes
    /// the interval mean anything. Without it the loop blocks for
    /// `idle_ceiling` — or for a fifteen-minute breaker backoff — and a sweep
    /// due one second later happens fifteen minutes late. The failure is
    /// invisible: everything still works, just less often than it says.
    ///
    /// ⚠ Returns the wait rather than mutating it, so the one place that
    /// decides how long to sleep stays the one place.
    fn maintain(
        &mut self,
        maintenance: &mut dyn Maintenance,
        now: Instant,
        wait: Duration,
    ) -> Duration {
        let due = match self.maintenance_due {
            // First time round: schedule, do not run. See `maintenance_due`.
            None => {
                let d = now + maintenance.interval();
                self.maintenance_due = Some(d);
                d
            }
            Some(d) => d,
        };
        if now >= due {
            maintenance.run();
            // ⚠ `now + interval`, not `due + interval`, for the reason
            // `enqueue_due` gives: a loop that was busy for a day must not owe
            // a backlog of sweeps and run them back to back.
            let next = now + maintenance.interval();
            self.maintenance_due = Some(next);
            return wait.min(next.saturating_duration_since(now));
        }
        wait.min(due.saturating_duration_since(now))
    }

    /// Ask the chosen account for its job. Separated so the token is spent in
    /// exactly one place.
    fn take(&mut self, id: i64, idle: bool, now: Instant, stats: &mut Stats) -> Option<Job> {
        let rt = self.accounts.get_mut(&id)?;
        match next_job(
            &mut rt.queue,
            &rt.breaker,
            &rt.local,
            &mut rt.bucket,
            idle,
            now,
        ) {
            Ok(job) => job,
            Err(Blocked::Backoff(_))
            | Err(Blocked::RateLimited(_))
            | Err(Blocked::LocalFault(_)) => {
                // ⚠⚠ UNREACHABLE TODAY, AND SAID SO RATHER THAN IMPLIED. This
                // comment claimed the opposite for about an hour — "reachable,
                // because the bucket refills between the two reads" — which is
                // false: `run` passes ONE `now` to both `choose` and this call,
                // `TokenBucket::refill` returns early when `dt <= 0`, and the
                // breaker cannot change in between. So `choose` and `next_job`
                // are guaranteed to agree and `stats.deferrals` is always 0.
                //
                // A property true in a comment and false in the code, in new
                // work, on the day that lesson was reread — for the third
                // session running.
                //
                // The branch is KEPT: `next_job` owns the rule and re-deriving
                // its answer here would be a second copy of it, which is the
                // arrangement that rots. It becomes reachable the moment
                // anything re-reads the clock between the two calls, or a
                // second thread touches an account's bucket. `lm-ingest`'s
                // publish guard is kept on the same terms.
                stats.deferrals += 1;
                None
            }
        }
    }

    fn record(
        &mut self,
        id: i64,
        job: Job,
        result: Result<PassReport, Fault>,
        now: Instant,
        stats: &mut Stats,
        progress: &mut dyn Progress,
    ) {
        // ⚠ Read off `job` before the `Err` arm moves its target into the
        // queue. `i64` is `Copy`, so this costs nothing and keeps the emit
        // below out of the borrow.
        let mailbox_id = job.target.mailbox_id;
        let Some(rt) = self.accounts.get_mut(&id) else {
            // The account was reconfigured away while its pass ran. Its result
            // is still counted; there is simply nowhere to record the health.
            //
            // ⚠ And no `sync:progress` either, deliberately: the account is
            // gone from the sidebar too, so an event naming it would ask the UI
            // to render a row that no longer exists. The `Started` already
            // emitted for this pass is the loose end, and it is the UI's to
            // reconcile against the account list it holds — which it must do
            // anyway, because an account can be removed mid-pass at any time.
            return;
        };
        let phase = match result {
            Ok(report) => {
                rt.breaker.on_success();
                // ⚠ BOTH. A pass that succeeded proves the keyring opened and
                // the credential refreshed, which is precisely what the local
                // breaker was doubting.
                rt.local.on_success();
                stats.passes += 1;
                stats.stored += report.stored;
                if report.refused {
                    stats.refusals += 1;
                }
                Phase::Finished {
                    stored: report.stored,
                    refused: report.refused,
                }
            }
            Err(fault) => {
                stats.failures += 1;
                if fault.server_fault {
                    rt.breaker.on_failure(now);
                } else {
                    // ⚠⚠ A non-server fault does NOT reset the breaker either.
                    // `on_success` here would let a broken credential clear a
                    // backoff earned by real connection failures, because every
                    // pass would "succeed" at failing early.
                    //
                    // ⚠ It counts against the LOCAL breaker instead. Until this
                    // line existed a non-server fault counted against nothing
                    // at all, and the comment below said the breaker prevented
                    // a hot loop while this branch was the one case where it
                    // could not. See `Runtime::local` for the measurement.
                    rt.local.on_failure(now);
                }
                // ⚠ Requeued at its own priority so a failure is retried rather
                // than forgotten. A breaker is what stops this becoming a hot
                // loop — `breaker` for the server's faults and `local` for
                // ours; once either opens, `choose` will not pick this account.
                // ⚠ The requeue is kept rather than dropped in favour of
                // waiting for `next_due`, because a `Command::Push` enqueues
                // directly and would walk straight past a delay that lived in
                // the scheduling rather than in a gate.
                rt.queue.push(job.target, job.priority);
                Phase::Failed {
                    detail: fault.detail,
                    server_fault: fault.server_fault,
                }
            }
        };
        // ⚠⚠ AFTER the breaker has been updated, which is the whole point of
        // emitting from here rather than from the caller. `breaker_state` read
        // one line earlier would report the state the pass was ENTERED in, so
        // the event that announces a failure would carry `Closed` and the
        // sidebar would go back to looking healthy at the exact moment it
        // stopped being so.
        progress.emit(SyncProgress {
            account_id: id,
            mailbox_id,
            phase,
            breaker: self.breaker_state(id),
            local: self.local_state(id),
        });
    }
}

enum Choice {
    Ask(i64),
    Wait(Duration),
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    fn t(a: i64, m: i64) -> Target {
        Target {
            account_id: a,
            mailbox_id: m,
        }
    }

    fn plan(account_id: i64, interval_secs: u64, mailboxes: &[i64]) -> AccountPlan {
        AccountPlan {
            account_id,
            interval: Duration::from_secs(interval_secs),
            targets: mailboxes.iter().map(|m| t(account_id, *m)).collect(),
        }
    }

    /// A virtual clock plus a scripted command channel.
    ///
    /// ⚠⚠ It RECORDS every duration it was asked to wait. That is the whole
    /// point: asserting the backoff ladder means asserting what the loop asked
    /// for, and a fake that merely advanced time would prove the loop waited
    /// without proving it waited the right amount.
    struct FakeTicker {
        now: Instant,
        waits: Rc<RefCell<Vec<Duration>>>,
        script: VecDeque<Command>,
    }

    impl FakeTicker {
        fn new(waits: Rc<RefCell<Vec<Duration>>>) -> Self {
            FakeTicker {
                now: Instant::now(),
                waits,
                script: VecDeque::new(),
            }
        }
    }

    impl Ticker for FakeTicker {
        fn now(&self) -> Instant {
            self.now
        }
        fn wait(&mut self, at_most: Duration) -> Option<Command> {
            self.waits.borrow_mut().push(at_most);
            self.now += at_most;
            self.script.pop_front()
        }
    }

    /// A `PassRunner` for tests that only drive [`Engine::handle`] and never
    /// reach a pass.
    ///
    /// ⚠ It panics if `run` is called rather than returning a plausible
    /// answer. A double that quietly succeeds would let a test claiming to
    /// exercise only command handling run a whole pass without saying so.
    struct NoRunner;
    impl PassRunner for NoRunner {
        fn run(&mut self, _t: Target, _c: &dyn Fn() -> bool) -> Result<PassReport, Fault> {
            panic!("NoRunner::run was called — this test was supposed to only handle commands");
        }
        fn close_idle_connections(&mut self) -> usize {
            0
        }
    }

    /// ⚠⚠ **THE COMMAND HAS TO REACH THE RUNNER, AND NOTHING ELSE ASSERTS
    /// THAT.** `Pool::close_all` is tested in `crate::pool`, and
    /// `lm-app`'s `Runner` calls it — but the wire between them is this arm of
    /// `handle`, and a `Command::CloseIdleConnections` that fell through to a
    /// `_ => {}` would leave every one of those tests green while a lid close
    /// did nothing at all. That is the shape this tree keeps finding: a proven
    /// mechanism with no caller.
    #[test]
    fn the_sleep_command_reaches_the_runner() {
        struct Counting(usize);
        impl PassRunner for Counting {
            fn run(&mut self, _t: Target, _c: &dyn Fn() -> bool) -> Result<PassReport, Fault> {
                panic!("a teardown must not run a pass");
            }
            fn close_idle_connections(&mut self) -> usize {
                self.0 += 1;
                0
            }
        }

        let mut e = Engine::new(Rate::default());
        let mut r = Counting(0);
        let now = Instant::now();

        e.handle(Command::CloseIdleConnections, now, &mut r);
        assert_eq!(r.0, 1, "PrepareForSleep did not reach the runner");

        // ⚠⚠ AND IT IS NOT SHUTDOWN. A suspend that stopped the engine would
        // leave a resumed machine never polling again until it was restarted —
        // a failure whose symptom is "mail stopped arriving after I closed the
        // lid", which nobody would attribute to a teardown.
        assert!(
            !e.stop_flag().load(Ordering::SeqCst),
            "closing idle connections stopped the engine"
        );
    }

    /// A runner that answers from a script and then shuts the engine down, so
    /// no test can hang if a rule stops firing.
    ///
    /// ⚠⚠ **Answers are keyed by ACCOUNT, not by call order**, and the first
    /// version of this double was positional. That is a wrong-premise bug of
    /// exactly the shape HANDOFF names: `one_accounts_backoff_does_not_stall`
    /// scripted `[fault, ok, fault, ok, fault, ok]` assuming the loop would
    /// alternate accounts. It does not — a successful account's job is not
    /// requeued, so its queue empties and the failing account runs alone. The
    /// script then handed account 1 a **success** in the middle, silently
    /// resetting the breaker the test existed to observe. Keying by account
    /// makes the script mean what it reads as.
    struct ScriptedRunner {
        answers: BTreeMap<i64, VecDeque<Result<PassReport, Fault>>>,
        seen: Vec<Target>,
        stop: Arc<AtomicBool>,
        /// Stop once this many passes have been asked for.
        limit: usize,
    }

    impl PassRunner for ScriptedRunner {
        /// ⚠ Nothing to close: this double owns no pools. Stated rather than
        /// defaulted — see [`PassRunner::close_idle_connections`].
        fn close_idle_connections(&mut self) -> usize {
            0
        }

        fn run(
            &mut self,
            target: Target,
            _cancelled: &dyn Fn() -> bool,
        ) -> Result<PassReport, Fault> {
            self.seen.push(target);
            if self.seen.len() >= self.limit {
                self.stop.store(true, Ordering::SeqCst);
            }
            self.answers
                .get_mut(&target.account_id)
                .and_then(|q| q.pop_front())
                .unwrap_or(Ok(PassReport {
                    target,
                    stored: 0,
                    refused: false,
                }))
        }
    }

    fn ok(target: Target, stored: usize) -> Result<PassReport, Fault> {
        Ok(PassReport {
            target,
            stored,
            refused: false,
        })
    }

    fn server_fault() -> Result<PassReport, Fault> {
        Err(Fault {
            detail: "connection reset".into(),
            server_fault: true,
        })
    }

    fn engine_with(plans: Vec<AccountPlan>) -> (Engine, Instant) {
        let mut e = Engine::new(Rate {
            // ⚠ A bucket wide enough that these tests measure the scheduler and
            // not the rate limiter. `the_token_bucket_defers` narrows it back.
            burst: 1000,
            per_second: 1000.0,
        });
        let now = Instant::now();
        e.configure(plans, now);
        (e, now)
    }

    /// `answers` is `(account_id, replies for that account, in order)`.
    fn drive(
        e: &mut Engine,
        answers: Vec<(i64, Vec<Result<PassReport, Fault>>)>,
        limit: usize,
    ) -> (Stats, Vec<Target>, Vec<Duration>) {
        let waits = Rc::new(RefCell::new(Vec::new()));
        let mut ticker = FakeTicker::new(waits.clone());
        let mut runner = ScriptedRunner {
            answers: answers
                .into_iter()
                .map(|(id, v)| (id, v.into()))
                .collect::<BTreeMap<_, _>>(),
            seen: Vec::new(),
            stop: e.stop_flag(),
            limit,
        };
        let stats = e.run(
            &mut ticker,
            &mut runner,
            &mut NoMaintenance,
            &mut NoProgress,
        );
        let w = waits.borrow().clone();
        (stats, runner.seen, w)
    }

    /// The loop exists at all: a configured account gets polled without anyone
    /// asking, which is the thing `--sync-once` could not do.
    #[test]
    fn a_configured_account_is_polled_without_being_asked() {
        let (mut e, _) = engine_with(vec![plan(1, 300, &[10])]);
        let (stats, seen, _) = drive(&mut e, vec![(1, vec![ok(t(1, 10), 3)])], 1);
        assert_eq!(seen, vec![t(1, 10)]);
        assert_eq!(stats.passes, 1);
        assert_eq!(stats.stored, 3);
    }

    /// ⚠⚠ 02 §8's ladder, asserted as DURATIONS THE LOOP ASKED FOR. This is the
    /// test the whole `Ticker` trait exists for — against a real clock it would
    /// take sixteen and a half minutes and nobody would run it.
    #[test]
    fn the_backoff_ladder_is_02_8s_and_the_loop_actually_sleeps_on_it() {
        // One account, one mailbox, a long interval so the only thing driving
        // the loop is the retry.
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let (stats, seen, waits) = drive(
            &mut e,
            vec![(
                1,
                vec![
                    server_fault(),
                    server_fault(),
                    server_fault(), // trips: BACKOFF[0] = 30 s
                    server_fault(), // BACKOFF[1] = 1 m
                    server_fault(), // BACKOFF[2] = 5 m
                    server_fault(), // BACKOFF[3] = 15 m
                    server_fault(), // saturates at 15 m
                    server_fault(), // ...and the wait AFTER this one is the
                                    // saturation the test is really about
                ],
            )],
            8,
        );
        assert_eq!(seen.len(), 8, "every attempt should have been made");
        assert_eq!(stats.failures, 8);

        // ⚠ EIGHT attempts for FIVE observable waits, and the arithmetic is the
        // point rather than a detail. The first two failures do not open the
        // breaker (02 §8 trips on the third), and the LAST failure's wait never
        // happens because the runner shuts the engine down on that call. A
        // seven-attempt version of this test asserted a fifth wait that the
        // shutdown pre-empted, and read as a missing saturation.

        // The waits the loop asked for, once the breaker was open. Everything
        // before the third failure is un-blocked and does not wait.
        let ladder: Vec<u64> = waits
            .iter()
            .map(|d| d.as_secs())
            .filter(|s| *s > 0)
            .collect();
        assert_eq!(
            ladder,
            vec![30, 60, 300, 900, 900],
            "02 §8's 30 s → 1 m → 5 m → 15 m, capped, and NOT wrapping back to 30"
        );
    }

    /// ⚠⚠ The rule that keeps a setup error out of the backoff. A missing
    /// credential fails every pass and will still be missing in fifteen
    /// minutes; a breaker cannot clear it and would present it as "mail is
    /// slow" rather than as the configuration error it is.
    #[test]
    fn a_non_server_fault_never_opens_the_breaker() {
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let bad = || {
            Err(Fault {
                detail: "no credential".into(),
                server_fault: false,
            })
        };
        let (stats, seen, waits) = drive(&mut e, vec![(1, vec![bad(), bad(), bad(), bad()])], 4);
        assert_eq!(seen.len(), 4);
        assert_eq!(stats.failures, 4);
        assert_eq!(
            e.breaker_state(1),
            BreakerState::Closed,
            "a credential fault tripped 02 §8's breaker"
        );
        // ⚠⚠ THIS TEST USED TO ASSERT `!waits.any(== 30)`, ON THE GROUND THAT
        // "a 30 s wait means the breaker opened on a non-server fault". THAT
        // PROXY WENT WRONG THE DAY THE LOCAL BREAKER LANDED, and it failed —
        // correctly — as the only red test in the crate. A 30 s wait no longer
        // implies 02 §8's breaker opened; it implies SOME breaker did.
        //
        // ⚠ The assertion that mattered is the one ABOVE and it still holds
        // untouched: `breaker_state(1)` is `Closed`. The rule this test defends
        // is "a setup error stays out of the SERVER's backoff", and that rule
        // is unchanged. What is replaced is the observable it was inferred
        // from — which is the difference between a test and its proxy.
        assert!(
            waits.iter().any(|d| d.as_secs() == 30),
            "a non-server fault must now be throttled by the LOCAL breaker"
        );
    }

    /// ⚠⚠ THE HOT LOOP, PINNED. Before the local breaker a non-server fault was
    /// requeued immediately and nothing slowed it: `record`'s comment said "the
    /// breaker is what stops this becoming a hot loop" while this was the one
    /// branch where no breaker was touched. `packaging/sleep-live.sh` measured
    /// the consequence on every run — **15 failures in 20 s**, which is exactly
    /// the token bucket's `burst 5 + 0.5/s × 20 s` and therefore proof that the
    /// bucket was the ONLY bound.
    ///
    /// ⚠ 10 §2.3: a refresh failure *"does not retry into a lockout"*. 0.75
    /// attempts a second is how a client earns one.
    #[test]
    fn a_local_fault_gets_02_8s_ladder_without_touching_the_server_breaker() {
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let bad = || {
            Err(Fault {
                detail: "no credential store".into(),
                server_fault: false,
            })
        };
        let (stats, seen, waits) = drive(
            &mut e,
            vec![(
                1,
                vec![
                    bad(),
                    bad(),
                    bad(), // trips: BACKOFF[0] = 30 s
                    bad(), // BACKOFF[1] = 1 m
                    bad(), // BACKOFF[2] = 5 m
                    bad(), // BACKOFF[3] = 15 m
                    bad(), // saturates at 15 m
                    bad(), // the wait after this one is pre-empted by shutdown
                ],
            )],
            8,
        );
        assert_eq!(seen.len(), 8);
        assert_eq!(stats.failures, 8);

        let ladder: Vec<u64> = waits
            .iter()
            .map(|d| d.as_secs())
            .filter(|s| *s > 0)
            .collect();
        assert_eq!(
            ladder,
            vec![30, 60, 300, 900, 900],
            "the same 30 s → 1 m → 5 m → 15 m ladder, capped and not wrapping"
        );

        // ⚠ THE WHOLE POINT, and the reason this is not simply "reuse the
        // breaker": 02 §8's breaker is a statement about the SERVER, and the
        // server did nothing. A user shown "backing off" here would go and
        // check a server that is fine.
        assert_eq!(
            e.breaker_state(1),
            BreakerState::Closed,
            "our own fault must not present as the server refusing us"
        );
    }

    /// ⚠ The direction that must NOT be symmetric: a server fault is not
    /// evidence that our keyring or credential is bad, so it must leave the
    /// local breaker alone. Without this, one flaky network would put an
    /// account into a local backoff that only a successful pass can clear.
    #[test]
    fn a_server_fault_does_not_trip_the_local_breaker() {
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let (_, seen, waits) = drive(
            &mut e,
            vec![(
                1,
                vec![
                    server_fault(),
                    server_fault(),
                    server_fault(),
                    server_fault(),
                ],
            )],
            4,
        );
        assert_eq!(seen.len(), 4);
        // The 30 s here is 02 §8's, and `breaker_state` proves which one it is.
        assert!(waits.iter().any(|d| d.as_secs() == 30));
        assert!(
            matches!(e.breaker_state(1), BreakerState::Open { .. }),
            "a server fault must open the SERVER breaker"
        );
    }

    /// ⚠ A success clears BOTH. A pass that completed proves the keyring opened
    /// and the credential refreshed — which is exactly what the local breaker
    /// was doubting — so leaving it open would strand a recovered account for
    /// up to fifteen minutes.
    #[test]
    fn a_success_clears_the_local_breaker() {
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let bad = || {
            Err(Fault {
                detail: "no credential store".into(),
                server_fault: false,
            })
        };
        // Three failures trip it, then a success, then three more must start
        // the ladder again at 30 s rather than continuing at 1 m.
        let (_, seen, waits) = drive(
            &mut e,
            vec![(
                1,
                vec![
                    bad(),
                    bad(),
                    bad(),
                    ok(t(1, 10), 1),
                    bad(),
                    bad(),
                    bad(),
                    bad(),
                ],
            )],
            8,
        );
        assert_eq!(seen.len(), 8);
        let ladder: Vec<u64> = waits
            .iter()
            .map(|d| d.as_secs())
            .filter(|s| *s > 0)
            .collect();
        // ⚠⚠ MEASURED, AND THE FIRST GUESS AT THIS VECTOR WAS WRONG — it said
        // `[30, 30, 60]`, forgetting that a SUCCESS drains the queue and leaves
        // the loop sleeping until the next periodic round. Recorded because the
        // rule is "run the thing, do not predict the output", and this is a
        // small instance of exactly that.
        //   30     — three failures trip the local breaker, BACKOFF[0]
        //   86370  — the success emptied the queue; 86400 s interval minus the
        //            30 s already slept. NOT a backoff at all.
        //   30     — ⚠ THE ASSERTION THAT MATTERS: the next trip starts at
        //            BACKOFF[0] again. A gate that merely closed would have
        //            continued the ladder at 60.
        assert_eq!(
            ladder,
            vec![30, 86_370, 30],
            "a success must reset the STEP, not merely close the gate"
        );
    }

    /// ⚠⚠ A non-server fault must not RESET the breaker either. Without this,
    /// an account backing off from real connection failures is released the
    /// moment one pass fails early on a bad credential — every pass "succeeds"
    /// at failing, and the backoff never holds.
    #[test]
    fn a_non_server_fault_does_not_clear_an_existing_backoff() {
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let (_, _, waits) = drive(
            &mut e,
            vec![(
                1,
                vec![
                    server_fault(),
                    server_fault(),
                    server_fault(), // opens at 30 s
                    Err(Fault {
                        detail: "no credential".into(),
                        server_fault: false,
                    }),
                    server_fault(), // must advance to 1 m, not restart at 30 s
                    server_fault(), // one more, so that advance is WAITED on
                ],
            )],
            6,
        );
        let ladder: Vec<u64> = waits
            .iter()
            .map(|d| d.as_secs())
            .filter(|s| *s > 0)
            .collect();
        // ⚠⚠ `[30, 60]` is the only outcome that distinguishes the three
        // behaviours, which is why the sixth attempt is here:
        //   held correctly     -> [30, 60]   (step advanced past the credential fault)
        //   breaker CLEARED    -> [30]       (failures reset; two more never re-trip)
        //   backoff RESTARTED  -> [30, 30]   (step went back to the bottom)
        // A five-attempt version could only ever produce [30] and so could not
        // tell "held" from "cleared" — it asserted the right rule and proved
        // nothing.
        assert_eq!(
            ladder,
            vec![30, 60],
            "the credential fault should neither open, clear, nor restart the breaker"
        );
    }

    /// 02 §8's coalescing, through the loop rather than through `Queue` alone:
    /// two mailboxes on one account and a refresh for one of them is still one
    /// pass per mailbox, not three.
    #[test]
    fn a_refresh_for_an_already_queued_mailbox_coalesces() {
        let (mut e, now) = engine_with(vec![plan(1, 86_400, &[10, 11])]);
        e.handle(Command::Refresh(t(1, 10)), now, &mut NoRunner);
        let (stats, seen, _) = drive(&mut e, vec![], 2);
        assert_eq!(stats.passes, 2);
        assert_eq!(
            seen,
            vec![t(1, 10), t(1, 11)],
            "the refreshed mailbox is promoted to the front and runs once"
        );
    }

    /// ⚠⚠ THE `Command::Outbound` ARM, WHICH HAD NO TEST AT ALL until
    /// 2026-09-07 — this file's own header had recorded `Priority::Outbound` as
    /// having no producer, and when one arrived in `lm-app` the arm that
    /// receives it was never exercised. The producer is a global-singleton
    /// channel send, which is why nothing reached it from below.
    ///
    /// Both mailboxes are due. Asking for an outbound drain on 11 must run 11
    /// FIRST: `Outbound` outranks `Periodic`, so an arm that enqueued at the
    /// polling priority would leave the write queue waiting behind a poll it
    /// was supposed to jump.
    /// ⚠⚠ THE COMPETING JOB IS QUEUED EXPLICITLY, AND THE FIRST DRAFT OF THIS
    /// TEST DID NOT DO THAT — `perturb-sync` E8 caught it STILL GREEN against
    /// an arm mutated to `Priority::Periodic`. `handle` runs before `drive`,
    /// and the periodic push happens INSIDE `run`, so the outbound target was
    /// the only job in the queue and its priority never arbitrated anything.
    /// The test passed on insertion order while claiming to measure precedence.
    #[test]
    fn an_outbound_command_outranks_a_periodic_poll() {
        let (mut e, now) = engine_with(vec![plan(1, 86_400, &[10, 11])]);
        e.enqueue(t(1, 10), Priority::Periodic);
        e.handle(Command::Outbound(t(1, 11)), now, &mut NoRunner);
        let (_, seen, _) = drive(&mut e, vec![], 2);
        assert_eq!(
            seen,
            vec![t(1, 11), t(1, 10)],
            "the mailbox with queued writes is promoted ahead of the ordinary poll"
        );
    }

    /// ⚠ AND THE OTHER SIDE OF THE SAME ARM, because the test above alone is
    /// satisfied by ANY priority above `Periodic` — including `Interactive`,
    /// which would silently let a background drain preempt something the user
    /// is waiting on. A person hitting refresh still goes first.
    #[test]
    fn a_users_refresh_still_outranks_an_outbound_drain() {
        let (mut e, now) = engine_with(vec![plan(1, 86_400, &[10, 11])]);
        e.handle(Command::Outbound(t(1, 11)), now, &mut NoRunner);
        e.handle(Command::Refresh(t(1, 10)), now, &mut NoRunner);
        let (_, seen, _) = drive(&mut e, vec![], 2);
        assert_eq!(
            seen,
            vec![t(1, 10), t(1, 11)],
            "the interactive refresh runs before the queued writes"
        );
    }

    /// ⚠⚠ THE HEAD-OF-LINE RULE. Account 1 is in backoff; account 2 must still
    /// run. A shared queue would block account 2 behind account 1's job, and a
    /// shared breaker would authorise it — which is why the queue is per
    /// account.
    #[test]
    fn one_accounts_backoff_does_not_stall_another_account() {
        // ⚠⚠ ACCOUNT 2 POLLS EVERY 5 s AND THAT IS LOAD-BEARING, not scenery.
        // A pass that SUCCEEDS is not requeued, so with a long interval a
        // healthy account runs exactly once and then has an empty queue —
        // there is nothing left for a backoff to stall, and the test passes
        // against an engine that stalls everything. The first version of this
        // test gave both accounts a 24-hour interval and asserted account 2 ran
        // three times; it ran once, for that reason and not because of the
        // rule under test. A short interval is what keeps account 2 wanting to
        // run for the whole of account 1's thirty-second backoff.
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10]), plan(2, 5, &[20])]);
        let (stats, seen, _) = drive(
            &mut e,
            vec![(1, vec![server_fault(), server_fault(), server_fault()])],
            8,
        );
        let for_2 = seen.iter().filter(|s| s.account_id == 2).count();
        assert!(
            for_2 >= 4,
            "account 2 ran only {for_2} times across account 1's backoff — it was \
             stalled behind it. seen: {seen:?}"
        );
        assert_eq!(stats.failures, 3, "seen: {seen:?}");
        assert_eq!(
            e.breaker_state(1),
            BreakerState::Open { step: 0 },
            "account 1 should be backing off"
        );
        assert_eq!(
            e.breaker_state(2),
            BreakerState::Closed,
            "account 2 caught account 1's breaker — the breakers are shared"
        );
    }

    /// ⚠ A refused UIDVALIDITY change is a real outcome, not a failure. Counting
    /// it against the breaker would back an account off for a condition that
    /// will be identical after the backoff.
    ///
    /// ⚠⚠ **THREE refusals, not one, and that is 02 §8's number rather than a
    /// round figure.** The breaker trips on the third consecutive failure, so a
    /// single miscounted refusal leaves it `Closed` and a one-refusal version of
    /// this test passes against code that counts every refusal as a failure.
    /// Three is the smallest number at which the miscount becomes visible.
    #[test]
    fn a_refused_uidvalidity_change_is_counted_but_does_not_open_the_breaker() {
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let refusal = || {
            Ok(PassReport {
                target: t(1, 10),
                stored: 0,
                refused: true,
            })
        };
        let (stats, _, _) = drive(&mut e, vec![(1, vec![refusal(), refusal(), refusal()])], 3);
        assert_eq!(stats.refusals, 3);
        assert_eq!(stats.failures, 0, "a refusal was counted as a failure");
        assert_eq!(
            e.breaker_state(1),
            BreakerState::Closed,
            "three refusals opened 02 §8's breaker — a backoff cannot clear a \
             UIDVALIDITY change, so the account would stall on a condition that \
             is identical after the wait"
        );
    }

    /// ⚠ The rate limiter makes the loop WAIT rather than drop work.
    ///
    /// ⚠ Named for what it asserts. An earlier name promised that "the deferral
    /// is visible"; this test never looked at `Stats::deferrals`, and could
    /// not have — that counter is unreachable (see `Engine::take`). A test
    /// named after a counter it does not read is how a dead field acquires the
    /// reputation of being covered.
    #[test]
    fn the_token_bucket_makes_the_loop_wait_for_a_token() {
        let mut e = Engine::new(Rate {
            burst: 1,
            per_second: 0.1, // one token per ten seconds
        });
        let now = Instant::now();
        e.configure(vec![plan(1, 86_400, &[10, 11, 12])], now);
        let (_, seen, waits) = drive(&mut e, vec![], 3);
        assert_eq!(seen.len(), 3, "all three eventually ran");
        assert!(
            waits.iter().any(|d| *d >= Duration::from_secs(5)),
            "the loop never waited for a token: {waits:?}"
        );
    }

    /// ⚠ Reconfiguring must not clear a backoff earned by a different account's
    /// problems — otherwise opening Settings retries every failing account.
    #[test]
    fn reconfiguring_keeps_an_existing_accounts_backoff() {
        let (mut e, now) = engine_with(vec![plan(1, 86_400, &[10])]);
        let (_, _, _) = drive(
            &mut e,
            vec![(1, vec![server_fault(), server_fault(), server_fault()])],
            3,
        );
        assert_eq!(e.breaker_state(1), BreakerState::Open { step: 0 });

        e.stop_flag().store(false, Ordering::SeqCst);
        e.configure(vec![plan(1, 86_400, &[10]), plan(2, 86_400, &[20])], now);
        assert_eq!(
            e.breaker_state(1),
            BreakerState::Open { step: 0 },
            "adding account 2 cleared account 1's backoff"
        );
    }

    /// ⚠ An account removed from the configuration stops being polled. The
    /// whole-set replacement is what makes this expressible.
    #[test]
    fn an_account_removed_from_the_configuration_stops_being_polled() {
        let (mut e, now) = engine_with(vec![plan(1, 86_400, &[10]), plan(2, 86_400, &[20])]);
        e.configure(vec![plan(2, 86_400, &[20])], now);
        let (_, seen, _) = drive(&mut e, vec![], 2);
        assert!(
            seen.iter().all(|s| s.account_id == 2),
            "a removed account was still polled: {seen:?}"
        );
    }

    /// ⚠⚠ Shutdown means no NEW pass starts, and queued work is NOT drained.
    ///
    /// ⚠ **Named for what it does not cover.** `run` also puts back a job it
    /// popped and then declined to run, and that branch is reachable only when
    /// another thread sets the flag between the pop and the check — which is
    /// the real case, the app's exit handler, and is unreachable from a
    /// single-threaded test. This is the `lm-ingest` publish-guard situation
    /// again: the guard is kept and the coverage is stated rather than implied.
    #[test]
    fn shutdown_starts_no_new_pass_and_leaves_queued_work_queued() {
        let (mut e, now) = engine_with(vec![plan(1, 86_400, &[10, 11])]);
        // ⚠ Queued explicitly. `configure` only sets a due time; the periodic
        // jobs are created by `enqueue_due` INSIDE the loop, which a loop that
        // exits on its first check never reaches — so a version of this test
        // that relied on configure() alone asserted against an empty queue and
        // would have passed against an engine that threw the work away.
        e.handle(Command::Refresh(t(1, 10)), now, &mut NoRunner);
        e.handle(Command::Refresh(t(1, 11)), now, &mut NoRunner);
        e.handle(Command::Shutdown, now, &mut NoRunner);
        let (stats, seen, _) = drive(&mut e, vec![], 1);
        assert!(seen.is_empty(), "a pass started after shutdown");
        assert_eq!(stats.passes, 0);
        assert_eq!(
            e.accounts.get(&1).map(|rt| rt.queue.len()),
            Some(2),
            "shutdown drained the queue — that work has no record anywhere else"
        );
    }

    /// ⚠⚠ A LOOP THAT WAS BLOCKED DOES NOT OWE A BURST OF CATCH-UP ROUNDS. An
    /// interval means "at most this long between polls", not "this many polls".
    ///
    /// The failure mode of getting it wrong is not a burst — coalescing hides
    /// that — it is that `next_due` stays permanently BEHIND `now`, so
    /// `enqueue_due` fires on every iteration, `choose` computes a zero wait,
    /// and the loop spins at full speed doing nothing. That presents as the
    /// application eating a core, which nobody would trace to a scheduler.
    #[test]
    fn a_missed_interval_owes_one_round_not_a_burst_of_catch_up_rounds() {
        let (mut e, now) = engine_with(vec![plan(1, 5, &[10])]);
        // The loop was blocked for a minute — twelve intervals' worth.
        let late = now + Duration::from_secs(60);
        e.enqueue_due(late);
        let rt = e.accounts.get(&1).expect("account 1");
        assert_eq!(rt.queue.len(), 1, "one target, one queued job");
        assert_eq!(
            rt.next_due,
            late + Duration::from_secs(5),
            "next_due is behind `now`, so enqueue_due fires every iteration and \
             the loop spins with a zero-length wait"
        );
    }

    /// ⚠⚠ Backfill is withheld while any account has other work — 02 §8's
    /// "running only when the queue is otherwise idle", a property of the WHOLE
    /// queue and not of one account.
    ///
    /// ⚠⚠ **THE BLOCKED ACCOUNT IS THE ENTIRE TEST.** The obvious version —
    /// a backfill on account 1 against a runnable interactive job on account 2 —
    /// asserts nothing about the idle gate at all: `Interactive` outranks
    /// `Backfill` in the queue's own ordering, so account 2 goes first whether
    /// the gate fires or not. It passed against `fn idle() -> true`. Account 2
    /// must WANT to run and be unable to, so that the only thing keeping
    /// account 1's backfill from running is the gate itself.
    #[test]
    fn backfill_is_withheld_while_a_blocked_account_still_has_work() {
        let (mut e, now) = engine_with(vec![plan(1, 86_400, &[10]), plan(2, 86_400, &[20])]);
        for rt in e.accounts.values_mut() {
            while rt.queue.pop(true).is_some() {}
            rt.next_due = now + Duration::from_secs(86_400);
        }
        // Account 2 wants to run and cannot: three failures open its breaker.
        {
            let rt = e.accounts.get_mut(&2).expect("account 2");
            for _ in 0..3 {
                rt.breaker.on_failure(now);
            }
        }
        e.enqueue(t(1, 10), Priority::Backfill);
        e.enqueue(t(2, 20), Priority::Interactive);

        let (_, seen, _) = drive(&mut e, vec![], 1);
        assert_eq!(
            seen.first(),
            Some(&t(2, 20)),
            "backfill ran while a blocked account still had an interactive job \
             queued — the idle gate did not fire. seen: {seen:?}"
        );
    }

    // --- 06 §5's maintenance hook -----------------------------------------

    /// Counts calls and reports a fixed interval.
    struct CountingMaintenance {
        every: Duration,
        runs: Rc<RefCell<usize>>,
    }

    impl Maintenance for CountingMaintenance {
        fn interval(&self) -> Duration {
            self.every
        }
        fn run(&mut self) {
            *self.runs.borrow_mut() += 1;
        }
    }

    /// Like `drive`, but with housekeeping attached. Returns the run count.
    fn drive_with_maintenance(
        e: &mut Engine,
        every: Duration,
        limit: usize,
    ) -> (usize, Vec<Target>, Vec<Duration>) {
        let waits = Rc::new(RefCell::new(Vec::new()));
        let runs = Rc::new(RefCell::new(0usize));
        let mut ticker = FakeTicker::new(waits.clone());
        let mut runner = ScriptedRunner {
            answers: BTreeMap::new(),
            seen: Vec::new(),
            stop: e.stop_flag(),
            limit,
        };
        let mut maint = CountingMaintenance {
            every,
            runs: runs.clone(),
        };
        e.run(&mut ticker, &mut runner, &mut maint, &mut NoProgress);
        let n = *runs.borrow();
        let w = waits.borrow().clone();
        (n, runner.seen, w)
    }

    /// ⚠⚠ **THE CLAIM 06 §5 ACTUALLY MAKES: "never during active sync".**
    ///
    /// The interval is ZERO, so housekeeping is due on every single iteration
    /// — and it must still not run, because the loop never reaches the arm
    /// where it has nothing to do. Five targets are enqueued in one go and
    /// consumed back to back.
    ///
    /// ⚠ This is what a `Maintenance` moved into the `Choice::Ask` arm, or
    /// called unconditionally at the top of the loop, would fail. A test that
    /// merely checked "a sweep happened eventually" would pass against both.
    #[test]
    fn maintenance_never_runs_while_there_is_a_pass_to_do() {
        let (mut e, _) = engine_with(vec![plan(1, 3600, &[10, 11, 12, 13, 14])]);
        let (runs, seen, _) = drive_with_maintenance(&mut e, Duration::ZERO, 5);
        assert_eq!(seen.len(), 5, "the queue did not stay busy: {seen:?}");
        assert_eq!(
            runs,
            0,
            "housekeeping ran with {} passes still queued",
            seen.len()
        );
    }

    /// ⚠ Scheduled, not run. A sweep on the first idle moment after launch
    /// lands in the middle of the initial sync — see `Engine::maintenance_due`.
    #[test]
    fn maintenance_does_not_run_on_the_first_idle_moment() {
        let (mut e, _) = engine_with(vec![]);
        let stop = e.stop_flag();
        // No accounts, so the very first iteration takes the Wait arm.
        let waits = Rc::new(RefCell::new(Vec::new()));
        let runs = Rc::new(RefCell::new(0usize));
        let mut ticker = FakeTicker::new(waits);
        let mut runner = ScriptedRunner {
            answers: BTreeMap::new(),
            seen: Vec::new(),
            stop: stop.clone(),
            limit: 1,
        };
        let mut maint = CountingMaintenance {
            every: Duration::from_secs(600),
            runs: runs.clone(),
        };
        // One iteration, then out.
        e.maintenance_due = None;
        let now = ticker.now();
        e.maintain(&mut maint, now, Duration::from_secs(60));
        assert_eq!(*runs.borrow(), 0, "housekeeping ran on the first look");
        assert_eq!(
            e.maintenance_due,
            Some(now + Duration::from_secs(600)),
            "the first look must SCHEDULE"
        );
        stop.store(true, Ordering::SeqCst);
        e.run(&mut ticker, &mut runner, &mut maint, &mut NoProgress);
    }

    #[test]
    fn maintenance_runs_once_its_interval_has_elapsed() {
        let mut e = Engine::new(Rate {
            burst: 1000,
            per_second: 1000.0,
        });
        let runs = Rc::new(RefCell::new(0usize));
        let mut maint = CountingMaintenance {
            every: Duration::from_secs(600),
            runs: runs.clone(),
        };
        let t0 = Instant::now();
        e.maintain(&mut maint, t0, Duration::from_secs(60));
        assert_eq!(*runs.borrow(), 0);

        e.maintain(
            &mut maint,
            t0 + Duration::from_secs(599),
            Duration::from_secs(60),
        );
        assert_eq!(*runs.borrow(), 0, "ran a second early");

        e.maintain(
            &mut maint,
            t0 + Duration::from_secs(600),
            Duration::from_secs(60),
        );
        assert_eq!(*runs.borrow(), 1);
    }

    /// ⚠⚠ The clamp. Without it the loop blocks for `idle_ceiling` — or for a
    /// fifteen-minute breaker backoff — and a sweep due one second later
    /// happens fifteen minutes late, with nothing anywhere reporting it.
    #[test]
    fn the_wait_is_clamped_to_the_next_maintenance_slot() {
        let mut e = Engine::new(Rate {
            burst: 1000,
            per_second: 1000.0,
        });
        let runs = Rc::new(RefCell::new(0usize));
        let mut maint = CountingMaintenance {
            every: Duration::from_secs(30),
            runs,
        };
        let t0 = Instant::now();
        // Schedules for t0 + 30.
        let w = e.maintain(&mut maint, t0, Duration::from_secs(900));
        assert_eq!(
            w,
            Duration::from_secs(30),
            "a 15-minute wait was not clamped to the 30-second slot"
        );
        // And after a run, the clamp is to the NEXT slot rather than to zero.
        let w = e.maintain(
            &mut maint,
            t0 + Duration::from_secs(30),
            Duration::from_secs(900),
        );
        assert_eq!(w, Duration::from_secs(30));
    }

    /// ⚠ A shorter wait is not lengthened. The clamp is a ceiling on the sleep,
    /// never a floor — an interactive refresh must not be delayed because a
    /// sweep is coming up.
    #[test]
    fn a_shorter_wait_is_not_stretched_to_the_maintenance_slot() {
        let mut e = Engine::new(Rate {
            burst: 1000,
            per_second: 1000.0,
        });
        let runs = Rc::new(RefCell::new(0usize));
        let mut maint = CountingMaintenance {
            every: Duration::from_secs(600),
            runs,
        };
        let w = e.maintain(&mut maint, Instant::now(), Duration::from_secs(5));
        assert_eq!(w, Duration::from_secs(5));
    }

    /// ⚠ `NoMaintenance::interval` must not overflow `Instant + Duration`,
    /// which is why it is not `Duration::MAX`. A panic here is a crash in the
    /// engine thread of every caller that opted out — the live harnesses and
    /// `--sync-once`.
    #[test]
    fn opting_out_of_maintenance_does_not_overflow_the_clock() {
        let mut e = Engine::new(Rate {
            burst: 1,
            per_second: 1.0,
        });
        let w = e.maintain(&mut NoMaintenance, Instant::now(), Duration::from_secs(60));
        assert_eq!(w, Duration::from_secs(60));
    }

    // -----------------------------------------------------------------------
    // 02 §5's `sync:progress`
    // -----------------------------------------------------------------------

    /// A [`Progress`] that records, behind a handle a test double can also
    /// hold.
    ///
    /// ⚠⚠ Shared rather than owned **so that a test can assert WHEN an event
    /// was emitted and not merely that it was**. Every rule worth having here
    /// is about ordering — before the network, after the breaker — and a sink
    /// that only produced a final list could not distinguish any of them from
    /// an implementation that emitted everything at the end.
    #[derive(Clone, Default)]
    struct Recorder(Rc<RefCell<Vec<SyncProgress>>>);

    impl Recorder {
        fn events(&self) -> Vec<SyncProgress> {
            self.0.borrow().clone()
        }
    }

    impl Progress for Recorder {
        fn emit(&mut self, p: SyncProgress) {
            self.0.borrow_mut().push(p);
        }
    }

    /// [`drive`] with the events kept.
    fn drive_p(
        e: &mut Engine,
        answers: Vec<(i64, Vec<Result<PassReport, Fault>>)>,
        limit: usize,
    ) -> (Stats, Vec<SyncProgress>) {
        let waits = Rc::new(RefCell::new(Vec::new()));
        let mut ticker = FakeTicker::new(waits);
        let mut runner = ScriptedRunner {
            answers: answers
                .into_iter()
                .map(|(id, v)| (id, v.into()))
                .collect::<BTreeMap<_, _>>(),
            seen: Vec::new(),
            stop: e.stop_flag(),
            limit,
        };
        let mut rec = Recorder::default();
        let stats = e.run(&mut ticker, &mut runner, &mut NoMaintenance, &mut rec);
        (stats, rec.events())
    }

    /// ⚠⚠ **THE ORDERING THE WHOLE EVENT EXISTS FOR.** A first sync runs for
    /// minutes; if `Started` were emitted after `runner.run` returned, 03
    /// §223's `syncing` dot would light only once there was nothing left to
    /// report and the account would look idle for exactly the period the dot
    /// describes.
    ///
    /// ⚠ Asserted by having the RUNNER read the recorder at the moment it is
    /// called. A test that only inspected the final event list would pass
    /// against an implementation that emitted `Started` and `Finished` back to
    /// back after the pass — which is the defect, and it is invisible in the
    /// list's contents.
    #[test]
    fn a_pass_announces_itself_before_the_network_not_after() {
        struct WitnessRunner {
            seen: Recorder,
            at_run: Vec<SyncProgress>,
            stop: Arc<AtomicBool>,
        }
        impl PassRunner for WitnessRunner {
            /// ⚠ Nothing to close: this double owns no pools. Stated rather than
            /// defaulted — see [`PassRunner::close_idle_connections`].
            fn close_idle_connections(&mut self) -> usize {
                0
            }

            fn run(
                &mut self,
                target: Target,
                _cancelled: &dyn Fn() -> bool,
            ) -> Result<PassReport, Fault> {
                self.at_run = self.seen.events();
                self.stop.store(true, Ordering::SeqCst);
                Ok(PassReport {
                    target,
                    stored: 7,
                    refused: false,
                })
            }
        }

        let (mut e, _) = engine_with(vec![plan(1, 300, &[10])]);
        let rec = Recorder::default();
        let mut runner = WitnessRunner {
            seen: rec.clone(),
            at_run: Vec::new(),
            stop: e.stop_flag(),
        };
        let mut ticker = FakeTicker::new(Rc::new(RefCell::new(Vec::new())));
        let mut sink = rec.clone();
        e.run(&mut ticker, &mut runner, &mut NoMaintenance, &mut sink);

        assert_eq!(
            runner.at_run.len(),
            1,
            "the pass should already have been announced when the network was \
             reached, got {:?}",
            runner.at_run
        );
        assert_eq!(runner.at_run[0].phase, Phase::Started);
        assert_eq!(runner.at_run[0].account_id, 1);
        assert_eq!(runner.at_run[0].mailbox_id, 10);
    }

    /// The pair: one `Started`, one `Finished`, and the count the UI renders.
    #[test]
    fn a_finished_pass_reports_what_it_stored() {
        let (mut e, _) = engine_with(vec![plan(1, 300, &[10])]);
        let (_, ev) = drive_p(&mut e, vec![(1, vec![ok(t(1, 10), 3)])], 1);
        assert_eq!(ev.len(), 2, "got {ev:?}");
        assert_eq!(ev[0].phase, Phase::Started);
        assert_eq!(
            ev[1].phase,
            Phase::Finished {
                stored: 3,
                refused: false
            }
        );
        assert_eq!(ev[1].mailbox_id, 10);
    }

    /// ⚠⚠ 04 §2.3 step 2's refusal is **not** a failure, and the event must not
    /// turn it into one. A red dot on an account that is working teaches the
    /// user to ignore the dot — which is the same argument
    /// `account_status` makes for not lighting `error` on a transient
    /// `last_error`.
    #[test]
    fn a_refusal_is_reported_as_finished_not_failed() {
        let (mut e, _) = engine_with(vec![plan(1, 300, &[10])]);
        let refused = Ok(PassReport {
            target: t(1, 10),
            stored: 0,
            refused: true,
        });
        let (_, ev) = drive_p(&mut e, vec![(1, vec![refused])], 1);
        assert_eq!(
            ev[1].phase,
            Phase::Finished {
                stored: 0,
                refused: true
            }
        );
        assert_eq!(
            ev[1].breaker,
            BreakerState::Closed,
            "a refusal must not open the breaker"
        );
    }

    /// ⚠⚠ **THE BREAKER IS THE STATE THE PASS PRODUCED, NOT THE ONE IT STARTED
    /// IN.** This is the assertion that pins the emit to *after*
    /// `Breaker::on_failure`. Read one line earlier, the event announcing the
    /// third consecutive failure would carry `Closed` — so the sidebar would go
    /// back to looking healthy at the exact moment it stopped being so, and
    /// every individual event would still look entirely reasonable.
    #[test]
    fn a_failure_carries_the_breaker_state_it_produced_not_the_one_before_it() {
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let (_, ev) = drive_p(
            &mut e,
            vec![(
                1,
                vec![
                    server_fault(),
                    server_fault(),
                    server_fault(), // TRIP_AFTER = 3, so this one opens it
                ],
            )],
            3,
        );
        let failures: Vec<_> = ev
            .iter()
            .filter(|p| matches!(p.phase, Phase::Failed { .. }))
            .collect();
        assert_eq!(failures.len(), 3, "got {ev:?}");
        assert_eq!(failures[0].breaker, BreakerState::Closed);
        assert_eq!(failures[1].breaker, BreakerState::Closed);
        assert_eq!(
            failures[2].breaker,
            BreakerState::Open { step: 0 },
            "the third consecutive failure trips 02 §8's breaker, and the event \
             that reports it must say so"
        );
    }

    /// ⚠⚠ The other half, and the reason `breaker` rides on EVERY event rather
    /// than only on failures: an account that recovers has to be told to stop
    /// showing a backoff. A sink that only heard about breakers when they
    /// opened would leave the dot stuck on the last bad news it received.
    #[test]
    fn a_recovering_account_is_told_the_breaker_closed_again() {
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let (_, ev) = drive_p(
            &mut e,
            vec![(
                1,
                vec![
                    server_fault(),
                    server_fault(),
                    server_fault(),
                    ok(t(1, 10), 1),
                ],
            )],
            4,
        );
        let last = ev.last().expect("at least one event");
        assert_eq!(
            last.phase,
            Phase::Finished {
                stored: 1,
                refused: false
            }
        );
        assert_eq!(
            last.breaker,
            BreakerState::Closed,
            "one success resets the breaker, and the event must carry the reset"
        );
    }

    /// A fault's own words reach the UI. ⚠ `server_fault` is carried rather
    /// than re-derived, so the rule about what counts against a breaker stays
    /// in one place — see [`Fault`].
    #[test]
    fn a_failure_carries_the_faults_detail_and_its_breaker_verdict() {
        let (mut e, _) = engine_with(vec![plan(1, 86_400, &[10])]);
        let (_, ev) = drive_p(
            &mut e,
            vec![(
                1,
                vec![Err(Fault {
                    detail: "no credential is stored for handle acct-1".into(),
                    server_fault: false,
                })],
            )],
            1,
        );
        assert_eq!(
            ev[1].phase,
            Phase::Failed {
                detail: "no credential is stored for handle acct-1".into(),
                server_fault: false,
            }
        );
    }

    /// Every event names the mailbox its pass was for, so a UI with several
    /// cannot attribute progress to the wrong one.
    #[test]
    fn each_event_names_the_mailbox_its_pass_was_for() {
        let (mut e, _) = engine_with(vec![plan(1, 300, &[10, 11])]);
        let (_, ev) = drive_p(&mut e, vec![(1, vec![ok(t(1, 10), 1), ok(t(1, 11), 2)])], 2);
        let mut boxes: Vec<i64> = ev.iter().map(|p| p.mailbox_id).collect();
        boxes.sort_unstable();
        boxes.dedup();
        assert_eq!(boxes, vec![10, 11], "got {ev:?}");
        for p in &ev {
            assert_eq!(p.account_id, 1);
        }
    }

    /// ⚠ [`NoProgress`] is the opt-out every other test in this module uses, so
    /// it is worth one assertion that it is genuinely inert rather than merely
    /// unobserved.
    #[test]
    fn opting_out_of_progress_emits_nothing_and_changes_no_outcome() {
        let (mut e, _) = engine_with(vec![plan(1, 300, &[10])]);
        let (with_sink, ev) = drive_p(&mut e, vec![(1, vec![ok(t(1, 10), 3)])], 1);
        assert_eq!(ev.len(), 2);

        let (mut e2, _) = engine_with(vec![plan(1, 300, &[10])]);
        let (without, _, _) = drive(&mut e2, vec![(1, vec![ok(t(1, 10), 3)])], 1);
        assert_eq!(
            with_sink, without,
            "a sink must observe the loop, never steer it"
        );
    }
}
