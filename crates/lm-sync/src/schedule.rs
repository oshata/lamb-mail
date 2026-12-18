//! The sync scheduler's decisions — [02 §8](../../../docs/02-architecture.md#8-sync-scheduling).
//!
//! **No I/O, no threads, no clock of its own.** This module decides *what to
//! sync next*, *whether an account is allowed to talk right now*, and *how long
//! to wait after a failure*. Something else owns the connections and does the
//! work.
//!
//! ⚠ That split is the same one `lm-thread` and `lm-imap`'s sync algorithm were
//! built on, and for the same reason: a decision that can only be exercised by
//! standing up a server is a decision nobody tests. Every rule here is a pure
//! function of state the caller passes in, including the time.
//!
//! # ⚠⚠ Time is a parameter, never read
//!
//! Nothing here calls `Instant::now`. The caller supplies `now`, which is what
//! lets the 30 s → 1 m → 5 m → 15 m backoff and the token bucket's refill be
//! tested at all — a schedule that can only be checked by waiting fifteen
//! minutes is a schedule nobody checks. `lm-blob`'s sweep took the same
//! decision for the same reason.
//!
//! # What 02 §8 asks for, and where each part is
//!
//! | §8 says | Here |
//! | --- | --- |
//! | five priorities, highest first | [`Priority`] |
//! | coalescing with a pass already queued | [`Queue::push`] |
//! | token bucket per account | [`TokenBucket`] |
//! | circuit breaker, three failures → backoff | [`Breaker`] |
//! | backoff 30 s → 1 m → 5 m → 15 m, capped | [`BACKOFF`] |
//! | state surfaced rather than hidden | [`Breaker::state`] |
//!
//! The offline write queue — §8's other half — is deliberately **not** here. It
//! is the outbound path, it needs a migration and an idempotency story, and it
//! is independent of deciding what to fetch.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// 02 §8's priorities, **highest first**.
///
/// ⚠ The derived `Ord` follows declaration order, so `Interactive < Backfill`
/// as integers while `Interactive` is the *higher* priority. The queue sorts
/// ascending and takes the front; naming that here because an `Ord` whose
/// direction is the opposite of the domain's is exactly the sort of thing that
/// gets "fixed" into a bug.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    /// A user opened a mailbox, hit refresh, or searched an unsynced range.
    Interactive,
    /// IDLE or JMAP push said something changed.
    Push,
    /// The offline write queue has pending operations.
    Outbound,
    /// The per-account poll interval elapsed.
    Periodic,
    /// Historical messages inside the sync window. ⚠ Runs only when the queue
    /// is otherwise idle — see [`Queue::pop`].
    Backfill,
}

/// What a job addresses. ⚠ Coalescing is keyed on this, so two jobs for the
/// same mailbox are the same work however they were triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Target {
    pub account_id: i64,
    pub mailbox_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub target: Target,
    pub priority: Priority,
    /// Monotonic, assigned by the queue. ⚠ Ties are broken by arrival so the
    /// order is total and reproducible; without it, two equal-priority jobs
    /// come out in whatever order the sort happened to leave them.
    pub seq: u64,
}

/// 02 §8's priority queue, with coalescing.
#[derive(Debug, Default)]
pub struct Queue {
    jobs: Vec<Job>,
    next_seq: u64,
}

impl Queue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues, **coalescing with any pass already queued for that target**.
    ///
    /// ⚠⚠ Coalescing RAISES priority and never lowers it. A mailbox with a
    /// periodic pass queued, which the user then opens, must be fetched at
    /// `Interactive` — the earlier job is the same work and the user is now
    /// waiting on it. Lowering would let a backfill demote an interactive pass
    /// that arrived first, and the symptom would be "the app is slow when I
    /// click things", which nobody would trace to here.
    ///
    /// ⚠ The sequence number is KEPT from the original enqueue, so raising a
    /// job's priority does not also send it to the back of its new class.
    /// Returns true when this coalesced into, or subsumed, existing work.
    ///
    /// # ⚠⚠ TWO KEY SHAPES, AND THE RULE BETWEEN THEM (2026-08-29)
    ///
    /// Jobs used to be keyed one-per-account with
    /// [`crate::engine::WHOLE_ACCOUNT`], so exact-target equality was the whole
    /// story. Mailbox-level jobs make two shapes coexist, and a pass covering
    /// the WHOLE account already covers any mailbox job for it. So:
    ///
    /// * a **mailbox** job pushed while a whole-account job is queued raises
    ///   that job's priority and adds nothing — the work is already scheduled;
    /// * a **whole-account** job pushed while mailbox jobs are queued REPLACES
    ///   them, because running both would fetch the same folder twice on two
    ///   connections.
    ///
    /// ⚠⚠ **AND IT INHERITS THE BEST PRIORITY AND THE EARLIEST SEQ OF WHAT IT
    /// SWALLOWS.** Both follow this type's existing rules rather than inventing
    /// any: coalescing "RAISES priority and never lowers it", and the sequence
    /// number is "KEPT from the original enqueue". Without the first, a
    /// `Periodic` poll swallowing an `Interactive` folder-open would silently
    /// demote something the user is waiting on — "the app is slow when I click
    /// things", with nothing reported anywhere. Without the second, it would
    /// keep its priority but go to the back of that class.
    pub fn push(&mut self, target: Target, priority: Priority) -> bool {
        // Exact same target — unchanged, and still the common case.
        if let Some(j) = self.jobs.iter_mut().find(|j| j.target == target) {
            if priority < j.priority {
                j.priority = priority;
            }
            return true;
        }

        let whole = crate::engine::WHOLE_ACCOUNT;
        let acct = target.account_id;

        if target.mailbox_id == whole {
            // Subsume this account's mailbox jobs, inheriting the best of what
            // they carried.
            let mut best_priority = priority;
            let mut best_seq = self.next_seq;
            let mut subsumed = false;
            for j in self.jobs.iter() {
                if j.target.account_id == acct && j.target.mailbox_id != whole {
                    subsumed = true;
                    if j.priority < best_priority {
                        best_priority = j.priority;
                    }
                    if j.seq < best_seq {
                        best_seq = j.seq;
                    }
                }
            }
            self.jobs
                .retain(|j| !(j.target.account_id == acct && j.target.mailbox_id != whole));
            self.jobs.push(Job {
                target,
                priority: best_priority,
                seq: best_seq,
            });
            // ⚠ Always advanced, even when an earlier seq was inherited, so no
            // two jobs can ever share one and `pop`'s (priority, seq) ordering
            // stays total.
            self.next_seq += 1;
            return subsumed;
        }

        // A mailbox job while a whole-account pass is already queued: that pass
        // will cover this folder, so raise it rather than queue the work twice.
        if let Some(j) = self
            .jobs
            .iter_mut()
            .find(|j| j.target.account_id == acct && j.target.mailbox_id == whole)
        {
            if priority < j.priority {
                j.priority = priority;
            }
            return true;
        }

        self.jobs.push(Job {
            target,
            priority,
            seq: self.next_seq,
        });
        self.next_seq += 1;
        false
    }

    /// The next job to run, or `None`.
    ///
    /// ⚠ `idle` is what 02 §8's "running only when the queue is otherwise idle"
    /// means: a caller that still has work in flight passes `false`, and
    /// backfill is withheld. Without the flag, backfill would be picked as soon
    /// as it was the only thing QUEUED, which is not the same thing as the
    /// system being idle.
    pub fn pop(&mut self, idle: bool) -> Option<Job> {
        let best = self
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| idle || j.priority != Priority::Backfill)
            .min_by_key(|(_, j)| (j.priority, j.seq))
            .map(|(i, _)| i)?;
        Some(self.jobs.remove(best))
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Every queued job, highest priority first. For the UI, and for tests.
    pub fn peek_all(&self) -> Vec<&Job> {
        let mut v: Vec<&Job> = self.jobs.iter().collect();
        v.sort_by_key(|j| (j.priority, j.seq));
        v
    }
}

/// 02 §8's per-account rate limiter.
///
/// ⚠ A token bucket rather than a fixed delay, because provider throttles are
/// about a rate over a window: a client that spaces requests evenly is slower
/// than one that bursts and then waits, and both stay inside the limit.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    capacity: f64,
    tokens: f64,
    per_second: f64,
    last: Instant,
}

impl TokenBucket {
    pub fn new(capacity: u32, per_second: f64, now: Instant) -> Self {
        TokenBucket {
            capacity: f64::from(capacity),
            tokens: f64::from(capacity),
            per_second,
            last: now,
        }
    }

    /// Takes one token if there is one.
    ///
    /// ⚠ Refills before checking, so a caller that has waited gets the benefit
    /// of the wait even if nothing else touched the bucket meanwhile.
    pub fn take(&mut self, now: Instant) -> bool {
        self.refill(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// How long until a token is available. `None` when one is available now.
    pub fn wait_for(&mut self, now: Instant) -> Option<Duration> {
        self.refill(now);
        if self.tokens >= 1.0 {
            return None;
        }
        let missing = 1.0 - self.tokens;
        Some(Duration::from_secs_f64(missing / self.per_second))
    }

    fn refill(&mut self, now: Instant) {
        // ⚠ `saturating_duration_since`: a caller passing a `now` older than
        // `last` would otherwise panic. Clocks going backwards is not this
        // module's problem to solve, but it is its problem not to crash on.
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        if dt <= 0.0 {
            return;
        }
        self.tokens = (self.tokens + dt * self.per_second).min(self.capacity);
        self.last = now;
    }
}

/// 02 §8's backoff schedule, capped.
pub const BACKOFF: [Duration; 4] = [
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
];

/// 02 §8: "three consecutive failures move the account to a backoff schedule".
pub const TRIP_AFTER: u32 = 3;

/// What the sidebar shows — 02 §8 requires this be surfaced, not hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Closed,
    /// Backing off until the given instant, at `BACKOFF[step]`.
    Open {
        step: usize,
    },
}

/// Per-account circuit breaker.
#[derive(Debug, Clone, Default)]
pub struct Breaker {
    failures: u32,
    step: usize,
    open_until: Option<Instant>,
}

impl Breaker {
    pub fn new() -> Self {
        Self::default()
    }

    /// ⚠ CONSECUTIVE failures. One success resets the count AND the backoff
    /// step — an account that fails twice, succeeds, then fails twice more is
    /// not a failing account, and treating it as one would put a working
    /// connection into a fifteen-minute backoff.
    pub fn on_success(&mut self) {
        self.failures = 0;
        self.step = 0;
        self.open_until = None;
    }

    pub fn on_failure(&mut self, now: Instant) {
        self.failures += 1;
        if self.failures < TRIP_AFTER {
            return;
        }
        // ⚠ The step advances on each failure ONCE tripped, and saturates at
        // the last entry rather than wrapping. A wrap would send a
        // fifteen-minute backoff back to thirty seconds, which is the opposite
        // of what a backoff is.
        let step = if self.open_until.is_some() {
            (self.step + 1).min(BACKOFF.len() - 1)
        } else {
            0
        };
        self.step = step;
        self.open_until = Some(now + BACKOFF[step]);
    }

    /// May this account talk right now?
    pub fn allows(&self, now: Instant) -> bool {
        match self.open_until {
            Some(t) => now >= t,
            None => true,
        }
    }

    pub fn state(&self) -> BreakerState {
        match self.open_until {
            Some(_) => BreakerState::Open { step: self.step },
            None => BreakerState::Closed,
        }
    }

    /// How long until this account may talk. `None` when it may now.
    pub fn wait_for(&self, now: Instant) -> Option<Duration> {
        let until = self.open_until?;
        (until > now).then(|| until.saturating_duration_since(now))
    }
}

/// Why a job that is at the front of the queue still cannot run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    /// The account's breaker is open. ⚠ Distinct from `RateLimited` because
    /// they mean different things to a user: one is "the server is refusing
    /// us", the other is "we are being polite".
    Backoff(Duration),
    RateLimited(Duration),
    /// A fault on OUR side of the connection is backing the account off.
    ///
    /// ⚠⚠ **A THIRD REASON AND NOT A KIND OF `Backoff`, because the two are
    /// about opposite parties.** 02 §8's breaker counts what the SERVER did;
    /// this counts what we could not do — a keyring that would not open, a
    /// credential that will not refresh. Folding them together would let a
    /// locked keyring present as *"the server is refusing us"*, which is the
    /// same misattribution `watch_health` exists to avoid on the UI side.
    LocalFault(Duration),
}

/// The whole decision: what should this account do next?
///
/// ⚠ Returns the REASON when nothing can run, rather than `None`. 02 §8 says
/// the breaker's state is "surfaced in the sidebar rather than hidden", and a
/// scheduler that answers "nothing" to both "you are throttled" and "there is
/// no work" cannot surface anything.
/// ⚠ `local` is the SECOND [`Breaker`], for faults on our side — see
/// [`Blocked::LocalFault`] and [`crate::engine`]'s `Runtime::local`. It is
/// checked FIRST, deliberately: when both are open the honest answer is the one
/// naming a cause we can act on, and a user told "the server is backing us off"
/// will go and look at the server.
pub fn next_job(
    queue: &mut Queue,
    breaker: &Breaker,
    local: &Breaker,
    bucket: &mut TokenBucket,
    idle: bool,
    now: Instant,
) -> Result<Option<Job>, Blocked> {
    if let Some(d) = local.wait_for(now) {
        return Err(Blocked::LocalFault(d));
    }
    if let Some(d) = breaker.wait_for(now) {
        return Err(Blocked::Backoff(d));
    }
    if queue.is_empty() {
        return Ok(None);
    }
    if let Some(d) = bucket.wait_for(now) {
        return Err(Blocked::RateLimited(d));
    }
    // ⚠ The token is taken only once a job is actually going to be returned.
    // Taking it before the `pop` would spend a token on a queue whose only
    // entry is a withheld backfill.
    match queue.pop(idle) {
        Some(j) => {
            bucket.take(now);
            Ok(Some(j))
        }
        None => Ok(None),
    }
}

/// Per-account scheduler state, for a caller that owns several accounts.
///
/// ⚠⚠ **[`crate::engine`] does NOT use this, and the reason is worth reading
/// before reaching for it.** It holds breakers and nothing else, so a caller
/// pairing it with one shared [`Queue`] gets the combination that does not
/// work: `Queue::pop` takes the global minimum over every account's jobs while
/// [`next_job`] checks the ONE breaker it was handed, so account 1's breaker
/// ends up authorising account 2's job — and an account in a fifteen-minute
/// backoff blocks the head of the queue for every account behind it. The engine
/// keeps a queue, a bucket **and** a breaker per account for that reason.
///
/// ⚠ Every test in this module uses a single account, which is why the
/// combination was never exercised here.
#[derive(Debug, Default)]
pub struct Accounts {
    breakers: HashMap<i64, Breaker>,
}

impl Accounts {
    pub fn breaker(&mut self, account_id: i64) -> &mut Breaker {
        self.breakers.entry(account_id).or_default()
    }

    pub fn state(&self, account_id: i64) -> BreakerState {
        self.breakers
            .get(&account_id)
            .map(Breaker::state)
            .unwrap_or(BreakerState::Closed)
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// `WHOLE_ACCOUNT`, spelled once so the intent reads in every test below.
    fn whole(a: i64) -> Target {
        t(a, crate::engine::WHOLE_ACCOUNT)
    }

    /// A whole-account pass already covers this folder, so pushing it must not
    /// queue the same work a second time on a second connection.
    #[test]
    fn a_mailbox_job_coalesces_into_a_whole_account_job_that_already_covers_it() {
        let mut q = Queue::new();
        q.push(whole(1), Priority::Periodic);
        let coalesced = q.push(t(1, 7), Priority::Push);
        assert!(
            coalesced,
            "a mailbox job was queued behind a pass covering it"
        );
        let j = q.pop(true).expect("a job");
        assert_eq!(j.target, whole(1));
        // ⚠ RAISED, per this type's existing rule. A push arriving behind a
        // periodic poll must not wait for the poll's turn.
        assert_eq!(j.priority, Priority::Push);
        assert!(q.pop(true).is_none(), "the mailbox job was queued as well");
    }

    /// The other direction: a whole-account job REPLACES the mailbox jobs it
    /// covers, rather than running the same folder twice.
    #[test]
    fn a_whole_account_job_subsumes_the_mailbox_jobs_it_covers() {
        let mut q = Queue::new();
        q.push(t(1, 7), Priority::Periodic);
        q.push(t(1, 9), Priority::Periodic);
        let subsumed = q.push(whole(1), Priority::Periodic);
        assert!(subsumed, "it reported adding fresh work");
        assert_eq!(q.pop(true).expect("a job").target, whole(1));
        assert!(q.pop(true).is_none(), "a subsumed mailbox job survived");
    }

    /// ⚠⚠ THE ONE THAT MATTERS. Without priority inheritance a `Periodic` poll
    /// swallows an `Interactive` folder-open and the user waits — "the app is
    /// slow when I click things", with nothing reported anywhere.
    #[test]
    fn subsuming_inherits_the_best_priority_so_a_user_action_is_never_demoted() {
        let mut q = Queue::new();
        q.push(t(1, 7), Priority::Interactive);
        q.push(whole(1), Priority::Periodic);
        let j = q.pop(true).expect("a job");
        assert_eq!(j.target, whole(1));
        assert_eq!(
            j.priority,
            Priority::Interactive,
            "a whole-account poll demoted the folder the user opened"
        );
    }

    /// ⚠ And the sequence number, by the same rule the doc already states for
    /// promotion: inheriting the priority but not the place would put the
    /// user's work at the back of its new class.
    #[test]
    fn subsuming_inherits_the_earliest_seq_so_it_keeps_its_place() {
        let mut q = Queue::new();
        // ⚠⚠ EVERY PRIORITY THE SAME, DELIBERATELY. An earlier version used
        // Interactive/Periodic and so failed when priority inheritance was
        // removed as well as when SEQ inheritance was — one test measuring two
        // things, which its control exposed by breaking two tests at once.
        // With one priority throughout, seq is the only thing that can decide.
        q.push(t(1, 7), Priority::Periodic); // asked for FIRST
        q.push(t(2, 7), Priority::Periodic); // a different account, second
        q.push(whole(1), Priority::Periodic); // subsumes account 1's
        assert_eq!(
            q.pop(true).expect("a job").target,
            whole(1),
            "account 1 lost its place in the queue by being subsumed"
        );
    }

    /// ⚠ Subsumption is PER ACCOUNT. Another account's work is not this
    /// account's to cancel.
    #[test]
    fn subsuming_does_not_touch_another_accounts_mailbox_jobs() {
        let mut q = Queue::new();
        q.push(t(2, 7), Priority::Periodic);
        q.push(whole(1), Priority::Periodic);
        let mut seen = vec![q.pop(true).unwrap().target, q.pop(true).unwrap().target];
        seen.sort_by_key(|x| x.account_id);
        assert_eq!(seen, vec![whole(1), t(2, 7)]);
    }

    fn t(a: i64, m: i64) -> Target {
        Target {
            account_id: a,
            mailbox_id: m,
        }
    }

    fn now() -> Instant {
        Instant::now()
    }

    /// ⚠⚠ THE ORDER 02 §8 SPECIFIES, asserted end to end rather than trusted
    /// to `derive(Ord)`. The derive follows declaration order, so
    /// `Interactive < Backfill` as integers while `Interactive` is the HIGHER
    /// priority — an inversion that reads like a bug and would be "fixed" into
    /// one.
    #[test]
    fn jobs_come_out_highest_priority_first() {
        let mut q = Queue::new();
        // Pushed in the wrong order on purpose.
        q.push(t(1, 5), Priority::Backfill);
        q.push(t(1, 4), Priority::Periodic);
        q.push(t(1, 3), Priority::Outbound);
        q.push(t(1, 2), Priority::Push);
        q.push(t(1, 1), Priority::Interactive);

        let got: Vec<Priority> = std::iter::from_fn(|| q.pop(true))
            .map(|j| j.priority)
            .collect();
        assert_eq!(
            got,
            vec![
                Priority::Interactive,
                Priority::Push,
                Priority::Outbound,
                Priority::Periodic,
                Priority::Backfill,
            ]
        );
    }

    /// ⚠ Ties break by arrival, so the order is total and reproducible.
    #[test]
    fn equal_priorities_run_in_arrival_order() {
        let mut q = Queue::new();
        for m in [7, 8, 9] {
            q.push(t(1, m), Priority::Push);
        }
        let got: Vec<i64> = std::iter::from_fn(|| q.pop(true))
            .map(|j| j.target.mailbox_id)
            .collect();
        assert_eq!(got, vec![7, 8, 9]);
    }

    /// 02 §8: "coalescing with any pass already queued".
    #[test]
    fn a_second_job_for_the_same_target_coalesces() {
        let mut q = Queue::new();
        assert!(
            !q.push(t(1, 1), Priority::Periodic),
            "first is not a coalesce"
        );
        assert!(q.push(t(1, 1), Priority::Periodic), "second is");
        assert_eq!(q.len(), 1);
    }

    /// ⚠⚠ COALESCING RAISES AND NEVER LOWERS. A mailbox with a periodic pass
    /// queued, which the user then opens, must be fetched at Interactive — it
    /// is the same work and the user is now waiting on it. The failure this
    /// prevents presents as "the app is slow when I click things", which nobody
    /// would trace back to a scheduler.
    #[test]
    fn coalescing_raises_priority_and_never_lowers_it() {
        let mut q = Queue::new();
        q.push(t(1, 1), Priority::Periodic);
        q.push(t(1, 1), Priority::Interactive);
        assert_eq!(q.peek_all()[0].priority, Priority::Interactive);

        // ...and the other direction must not demote it.
        q.push(t(1, 1), Priority::Backfill);
        assert_eq!(
            q.peek_all()[0].priority,
            Priority::Interactive,
            "a backfill demoted an interactive pass"
        );
    }

    /// ⚠ Raising priority keeps the original sequence number, so a promoted job
    /// does not also go to the back of its new class.
    #[test]
    fn a_promoted_job_keeps_its_place_in_the_new_class() {
        let mut q = Queue::new();
        q.push(t(1, 1), Priority::Periodic); // seq 0
        q.push(t(1, 2), Priority::Interactive); // seq 1
        q.push(t(1, 1), Priority::Interactive); // promotes seq 0

        let order: Vec<i64> = q.peek_all().iter().map(|j| j.target.mailbox_id).collect();
        assert_eq!(order, vec![1, 2], "the promoted job lost its arrival order");
    }

    /// 02 §8: backfill runs "only when the queue is otherwise idle".
    ///
    /// ⚠ `idle` is the CALLER's notion of idle, not "backfill is the only thing
    /// queued". A caller with work in flight passes false.
    #[test]
    fn backfill_is_withheld_until_the_caller_says_it_is_idle() {
        let mut q = Queue::new();
        q.push(t(1, 1), Priority::Backfill);
        assert!(q.pop(false).is_none(), "backfill ran while busy");
        assert!(q.pop(true).is_some(), "backfill never ran when idle");
    }

    #[test]
    fn a_higher_priority_job_still_runs_while_busy() {
        let mut q = Queue::new();
        q.push(t(1, 1), Priority::Backfill);
        q.push(t(1, 2), Priority::Push);
        let j = q.pop(false).expect("push should run while busy");
        assert_eq!(j.priority, Priority::Push);
    }

    // --- the token bucket ---------------------------------------------------

    #[test]
    fn the_bucket_allows_a_burst_then_throttles() {
        let start = now();
        let mut b = TokenBucket::new(3, 1.0, start);
        assert!(
            b.take(start) && b.take(start) && b.take(start),
            "burst of 3"
        );
        assert!(!b.take(start), "the fourth must be refused");
        assert!(b.wait_for(start).is_some());
    }

    /// ⚠ Time is a PARAMETER. A refill that could only be tested by sleeping is
    /// a refill nobody tests.
    #[test]
    fn the_bucket_refills_over_time_and_caps_at_capacity() {
        let start = now();
        let mut b = TokenBucket::new(2, 1.0, start);
        assert!(b.take(start) && b.take(start));
        assert!(!b.take(start));

        assert!(b.take(start + Duration::from_secs(1)), "one token after 1s");
        // Long gap: must cap at capacity rather than accumulating.
        let later = start + Duration::from_secs(3600);
        assert!(b.take(later) && b.take(later));
        assert!(!b.take(later), "the bucket accumulated past its capacity");
    }

    /// ⚠ A clock that goes backwards must not panic. `Instant` subtraction does.
    #[test]
    fn a_now_earlier_than_the_last_refill_does_not_panic() {
        let start = now() + Duration::from_secs(10);
        let mut b = TokenBucket::new(1, 1.0, start);
        assert!(b.take(start));
        let earlier = start - Duration::from_secs(5);
        assert!(!b.take(earlier));
    }

    // --- the circuit breaker ------------------------------------------------

    /// 02 §8: "three consecutive failures".
    #[test]
    fn the_breaker_trips_on_the_third_failure_not_the_first() {
        let n = now();
        let mut b = Breaker::new();
        b.on_failure(n);
        assert!(b.allows(n), "one failure must not trip it");
        b.on_failure(n);
        assert!(b.allows(n), "two failures must not trip it");
        b.on_failure(n);
        assert!(!b.allows(n), "three consecutive failures must trip it");
        assert_eq!(b.state(), BreakerState::Open { step: 0 });
        assert_eq!(b.wait_for(n), Some(BACKOFF[0]));
    }

    /// ⚠⚠ CONSECUTIVE. An account that fails twice, succeeds, then fails twice
    /// more is not a failing account — treating it as one puts a working
    /// connection into backoff.
    #[test]
    fn a_success_resets_the_failure_count_and_the_backoff_step() {
        let n = now();
        let mut b = Breaker::new();
        b.on_failure(n);
        b.on_failure(n);
        b.on_success();
        b.on_failure(n);
        b.on_failure(n);
        assert!(b.allows(n), "non-consecutive failures tripped the breaker");

        // And after a real trip, one success clears the step.
        b.on_failure(n);
        assert!(!b.allows(n));
        b.on_success();
        assert!(b.allows(n));
        assert_eq!(b.state(), BreakerState::Closed);
    }

    /// 02 §8's schedule, and ⚠ it SATURATES rather than wrapping — a wrap would
    /// send a fifteen-minute backoff back to thirty seconds, which is the
    /// opposite of a backoff.
    #[test]
    fn the_backoff_walks_the_schedule_and_caps_at_the_last_entry() {
        let n = now();
        let mut b = Breaker::new();
        for _ in 0..TRIP_AFTER {
            b.on_failure(n);
        }
        assert_eq!(b.wait_for(n), Some(BACKOFF[0]), "30s");

        let mut seen = vec![BACKOFF[0]];
        for _ in 0..6 {
            b.on_failure(n);
            seen.push(b.wait_for(n).expect("still open"));
        }
        assert_eq!(
            seen,
            vec![
                BACKOFF[0], BACKOFF[1], BACKOFF[2], BACKOFF[3], BACKOFF[3], BACKOFF[3], BACKOFF[3],
            ],
            "the schedule wrapped instead of capping"
        );
        assert_eq!(BACKOFF[3], Duration::from_secs(15 * 60));
    }

    #[test]
    fn the_breaker_reopens_once_the_backoff_has_elapsed() {
        let n = now();
        let mut b = Breaker::new();
        for _ in 0..TRIP_AFTER {
            b.on_failure(n);
        }
        assert!(!b.allows(n));
        assert!(b.allows(n + BACKOFF[0]), "still closed after the backoff");
    }

    // --- the whole decision -------------------------------------------------

    /// ⚠⚠ The reason is RETURNED, not swallowed. 02 §8 requires the breaker's
    /// state to be surfaced; a scheduler that answers "nothing" to both
    /// "throttled" and "no work" cannot surface anything.
    #[test]
    fn a_blocked_account_says_why_and_for_how_long() {
        let n = now();
        let mut q = Queue::new();
        q.push(t(1, 1), Priority::Interactive);
        let mut bucket = TokenBucket::new(4, 1.0, n);
        let mut br = Breaker::new();
        for _ in 0..TRIP_AFTER {
            br.on_failure(n);
        }
        match next_job(&mut q, &br, &Breaker::new(), &mut bucket, true, n) {
            Err(Blocked::Backoff(d)) => assert_eq!(d, BACKOFF[0]),
            other => panic!("expected a backoff reason, got {other:?}"),
        }

        // ...and rate limiting is a DIFFERENT reason.
        let br = Breaker::new();
        let mut bucket = TokenBucket::new(1, 1.0, n);
        q.push(t(1, 2), Priority::Interactive);
        assert!(next_job(&mut q, &br, &Breaker::new(), &mut bucket, true, n)
            .unwrap()
            .is_some());
        match next_job(&mut q, &br, &Breaker::new(), &mut bucket, true, n) {
            Err(Blocked::RateLimited(_)) => {}
            other => panic!("expected rate limiting, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_queue_is_not_an_error() {
        let n = now();
        let mut q = Queue::new();
        let br = Breaker::new();
        let mut bucket = TokenBucket::new(4, 1.0, n);
        assert_eq!(
            next_job(&mut q, &br, &Breaker::new(), &mut bucket, true, n).unwrap(),
            None
        );
    }

    /// ⚠ A token must not be spent on a queue whose only entry is a withheld
    /// backfill — otherwise a busy system slowly drains its own rate limit
    /// doing nothing.
    #[test]
    fn a_withheld_backfill_does_not_cost_a_token() {
        let n = now();
        let mut q = Queue::new();
        q.push(t(1, 1), Priority::Backfill);
        let br = Breaker::new();
        let mut bucket = TokenBucket::new(1, 0.0001, n);
        assert_eq!(
            next_job(&mut q, &br, &Breaker::new(), &mut bucket, false, n).unwrap(),
            None
        );
        // The token is still there for real work.
        q.push(t(1, 2), Priority::Interactive);
        assert!(
            next_job(&mut q, &br, &Breaker::new(), &mut bucket, false, n)
                .unwrap()
                .is_some(),
            "the withheld backfill spent the token"
        );
    }

    #[test]
    fn per_account_breakers_are_independent() {
        let n = now();
        let mut accts = Accounts::default();
        for _ in 0..TRIP_AFTER {
            accts.breaker(1).on_failure(n);
        }
        assert!(matches!(accts.state(1), BreakerState::Open { .. }));
        assert_eq!(
            accts.state(2),
            BreakerState::Closed,
            "account 2 was affected"
        );
    }
}
