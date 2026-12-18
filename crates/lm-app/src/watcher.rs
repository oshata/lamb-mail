//! 04 §2.5's IDLE watchers, as they run in the shipped binary.
//!
//! [`lm_sync::watch`] is the loop; this is the supervisor around it — open a
//! connection, watch until something stops it, decide whether to reconnect, and
//! park while the machine suspends.
//!
//! ```text
//!   park while suspending ─▶ fetch credential ─▶ open ─▶ SELECT ─▶ watch …
//!        ▲                        │                │                │
//!        └──── Cancelled ─────────┴── backoff ◀────┴──── Failed ◀───┘
//! ```
//!
//! # ⚠⚠ One watcher per ACCOUNT, on INBOX, and why not per mailbox
//!
//! `IDLE` reports on the currently selected mailbox and nothing else, so
//! watching N folders costs N connections. 04 §2.1's ceiling is 4 and Gmail's
//! is 15 — and Gmail drops the OLDEST connection when exceeded, silently, which
//! on an account with a dozen watched folders is a watcher being killed every
//! time a pass opens a socket. INBOX is where unsolicited mail arrives; the
//! rest is what the poll interval is for.
//! ⚠ The cost, stated: opening a non-INBOX mailbox does NOT get push. It gets
//! the account's normal poll, same as before this module existed.
//!
//! # ⚠ Why the credential is fetched on the watcher's own thread
//!
//! `lm-app`'s Runner opens its credential store LAZILY, on the first pass, so a
//! machine with no Secret Service pays nothing until it must. Opening eagerly
//! in `sync_engine::spawn` to hand watchers a credential would undo that for
//! every launch with an account configured. So each watcher opens on its own
//! thread, after startup has returned, and a failure backs off rather than
//! failing the launch.
//! ⚠⚠ THE INSTANCE IS SHARED, NOT REBUILT. `RefreshingCredentials` serialises
//! refreshes through `lm_oauth::Refresher`'s per-account locks, and a watcher
//! holding its own copy would serialise against nothing while looking as though
//! it did — two threads refreshing the same account at once is precisely what
//! 10 §2.3's locking exists to prevent.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use lm_sync::driver::ImapConnection;
use lm_sync::engine::Command;
use lm_sync::schedule::Target;
use lm_sync::watch::{Stopped, WatchLimits};
use lm_sync::Account;

/// How long the mailbox a watcher selects is called.
///
/// ⚠ Not configurable, and deliberately not read from the account's watched
/// set: see the module docs. A per-mailbox watcher is a connection-count
/// decision, not a preference.
const WATCHED: &str = "INBOX";

/// 02 §8's backoff shape, borrowed rather than reinvented.
///
/// ⚠⚠ THE FLOOR IS NOT ZERO AND MUST NOT BE. A server that refuses `IDLE` — or
/// an account whose credential is permanently bad — fails immediately, and a
/// supervisor that reconnected at once would be a hot loop against somebody
/// else's server. That is the failure `lm_sync::schedule`'s breaker exists to
/// prevent for passes, and a watcher is outside the breaker entirely because it
/// is not a job.
const BACKOFF_MIN: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(15 * 60);

/// How often a parked supervisor re-checks whether it may resume.
///
/// ⚠ Only reached while suspending or backing off, so it costs nothing in the
/// steady state — the steady state is blocked in `IDLE`, not here.
const PARK_TICK: Duration = Duration::from_millis(250);

/// Everything one watcher needs. ⚠ Cloned per account, so every field is either
/// cheap or already shared.
pub struct WatchDeps {
    pub policy: lm_policy::EgressPolicy,
    pub tls: Arc<lm_imap::rustls::ClientConfig>,
    pub creds: Arc<crate::shared_creds::SharedCredentials>,
    pub store: crate::sync_engine::Pooled,
    pub tx: Sender<Command>,
    /// Set by [`crate::sleep`] around a suspend.
    pub suspending: Arc<AtomicBool>,
    /// The engine's stop flag — shutdown, not suspend.
    pub stop: Arc<AtomicBool>,
    pub limits: WatchLimits,
}

/// Start one watcher thread per account.
///
/// ⚠ Returns nothing to join. A watcher is a daemon for the process, like the
/// sleep listener: it holds no state the shutdown path needs and stopping it is
/// a matter of setting `stop`, which `Handle::shutdown` already does.
pub fn spawn_all(accounts: &[Account], deps: WatchDeps) -> usize {
    let mut started = 0;
    for account in accounts {
        let a = account.clone();
        let d = WatchDeps {
            policy: deps.policy.clone(),
            tls: deps.tls.clone(),
            creds: deps.creds.clone(),
            store: deps.store.clone(),
            tx: deps.tx.clone(),
            suspending: deps.suspending.clone(),
            stop: deps.stop.clone(),
            limits: deps.limits,
        };
        let name = format!("lm-idle-{}", a.id);
        // ⚠⚠ TAKEN HERE, IN THE PARENT, AND MOVED INTO THE THREAD. Taking it
        // inside `supervise` would leave a window between the spawn returning
        // and the thread being scheduled, in which a pass sees no reservation
        // and widens the pool for an account that is about to have a watcher.
        // ⚠ The account's pool is tightened by 04 §2.1's reserve for exactly as
        // long as this ticket is held — see `crate::watch_reserve`.
        let started_ok = reserve_then_start(a.id, |ticket| {
            std::thread::Builder::new()
                .name(name.clone())
                .spawn(move || {
                    // ⚠ A GUARD, NOT A CALL AT EACH `return`. `supervise` has
                    // two permanent exits today and this covers both, plus a
                    // panic, plus whatever the third one turns out to be.
                    let _reservation = crate::watch_reserve::Reservation::hold(ticket);
                    supervise(a, d)
                })
                .map(|_| ())
        });
        match started_ok {
            Ok(()) => started += 1,
            // ⚠ Reported, never fatal. No IDLE means the account polls on its
            // interval, which is what it did before this module existed.
            Err(e) => {
                eprintln!("lm-mail: could not start {name} ({e}); this account will poll only")
            }
        }
    }
    started
}

/// Take the account's reservation, try to start its watcher, and give the
/// reservation back if the watcher never started.
///
/// ⚠⚠ EXTRACTED PURELY SO THE FAILURE BRANCH CAN BE TESTED, and that is worth
/// saying rather than hiding. Session 22 shipped this invariant with the note
/// *"nothing constructs `WatchDeps` outside a running application"* — which was
/// true, and meant the ONE case that was actually live (an account whose
/// watcher failed to spawn keeping its pool tightened for the life of the
/// process) was the one case no test could reach.
///
/// ⚠ The seam is the SPAWN, not the deps. Injecting a thread-spawner alone
/// would not have helped: a caller still needs a policy, a TLS config, a
/// credential store, a store handle and a channel just to call `spawn_all`.
/// Taking the whole "start it" step as a closure is what removes all of them.
///
/// ⚠ `Ticket` is `Copy`, so the closure gets its own. On `Ok` the thread owns
/// one and holds it in a [`crate::watch_reserve::Reservation`]; on `Err` the
/// thread does not exist, nothing holds a guard, and releasing here is the only
/// thing that ever will.
fn reserve_then_start<E>(
    account_id: i64,
    start: impl FnOnce(crate::watch_reserve::Ticket) -> Result<(), E>,
) -> Result<(), E> {
    // ⚠ BEFORE the start, not after. Taking it inside `supervise` would leave a
    // window — between the spawn returning and the thread being scheduled — in
    // which a pass sees no reservation and widens the pool for an account that
    // is about to have a watcher.
    let ticket = crate::watch_reserve::reserve(account_id);
    match start(ticket) {
        Ok(()) => Ok(()),
        Err(e) => {
            crate::watch_reserve::release(ticket);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ⚠ `watch_reserve`'s table is process-global; these serialise behind its
    // guard rather than trusting cargo's scheduling.
    use crate::watch_reserve::{locked_for_test, reserved, Reservation};

    /// ⚠⚠ THE CASE THAT WAS LIVE AND UNTESTABLE UNTIL `reserve_then_start`
    /// existed. `spawn_all` reports a failed spawn and carries on, so before
    /// this the account polled a slot short for the whole life of the process
    /// to leave room for a watcher that had never started.
    #[test]
    fn a_watcher_that_never_started_gives_its_reservation_back() {
        let _g = locked_for_test();
        let r: Result<(), &str> = reserve_then_start(1, |_ticket| Err("could not start thread"));
        assert_eq!(
            r,
            Err("could not start thread"),
            "the error must reach the caller"
        );
        assert!(
            !reserved(1),
            "a watcher that never started kept its account's pool tightened"
        );
    }

    /// ⚠ THE CONTROL. A version that released unconditionally would pass the
    /// test above and hand every running watcher's slot away.
    #[test]
    fn a_watcher_that_started_keeps_its_reservation() {
        let _g = locked_for_test();
        let mut held = None;
        let r: Result<(), &str> = reserve_then_start(1, |ticket| {
            // Standing in for the thread, which is what owns the guard in
            // production.
            held = Some(Reservation::hold(ticket));
            Ok(())
        });
        assert_eq!(r, Ok(()));
        assert!(
            reserved(1),
            "a running watcher's reservation was given away"
        );
        drop(held);
        assert!(!reserved(1), "and it comes back when the watcher ends");
    }

    /// ⚠ One account's failed spawn must not widen or narrow another's pool.
    #[test]
    fn a_failed_spawn_does_not_touch_another_accounts_reservation() {
        let _g = locked_for_test();
        let _live = Reservation::hold(crate::watch_reserve::reserve(2));
        let _: Result<(), &str> = reserve_then_start(1, |_| Err("no thread"));
        assert!(!reserved(1));
        assert!(reserved(2), "account 2's watcher is still running");
    }
}

/// True when the watcher should stop what it is doing, for either reason.
///
/// ⚠ Shutdown and suspend are folded together HERE and separated by the caller,
/// because `lm_sync::watch` needs one predicate and the supervisor needs to
/// know which one fired — reconnect after a suspend, exit after a shutdown.
fn interrupted(d: &WatchDeps) -> bool {
    d.stop.load(Ordering::SeqCst) || d.suspending.load(Ordering::SeqCst)
}

/// Sleep in small steps, returning early if shutdown arrives.
///
/// ⚠ Not `thread::sleep(backoff)`. A fifteen-minute backoff would otherwise
/// keep the process alive for fifteen minutes after the user closed the window.
fn park(d: &WatchDeps, how_long: Duration) {
    let deadline = std::time::Instant::now() + how_long;
    while std::time::Instant::now() < deadline {
        if d.stop.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(PARK_TICK);
    }
}

/// ⚠ Read at the production edge, like `sync_engine`'s — everything below takes
/// `now` as a parameter for the reason `lm_sync::schedule` gives, and this is
/// where that chain ends for a watcher.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn supervise(account: Account, d: WatchDeps) {
    // ⚠⚠ THIS IS THE LINE THE COMMENT ABOVE PROMISED WOULD CHANGE, and it has
    // (2026-08-29). It used to be `WHOLE_ACCOUNT` unconditionally — a
    // DELIBERATE under-claim, because a push naming a mailbox id "would be
    // coalesced against a key nothing else uses and could sit behind a
    // whole-account job that already covers it". `Queue::push` now subsumes in
    // both directions, so naming the folder is honest rather than risky.
    //
    // ⚠ RESOLVED LAZILY AND CACHED, for two reasons that are not tidiness:
    //   · At watcher start INBOX may have NO ROW. Mailboxes are discovered by
    //     the first pass, so a watcher racing a fresh account would resolve
    //     nothing — and inventing a row id here is exactly what `plan_mailbox`
    //     refuses to do.
    //   · It is a store read on the WATCH THREAD, the one thread holding a
    //     connection outside the pool. Once, on the reconnect path, not per
    //     push: an IDLE wake must cost no store access.
    // ⚠ Falls back to `WHOLE_ACCOUNT` until the row exists — the old
    //   under-claim, kept as the honest answer for "I do not know the id yet"
    //   rather than as the permanent behaviour.
    //
    // ⚠⚠ AND "UNTIL THE ROW EXISTS" WAS NOT WHAT IT DID, MEASURED. This
    // resolve runs once per CONNECT, and `lm_sync::watch::watch` loops
    // internally — `Woke::Refresh` does a NOOP and keeps going — so `watch`
    // only returns when the connection ends. A watcher that connected before
    // the first pass discovered INBOX therefore pushed `WHOLE_ACCOUNT` for the
    // LIFE OF THE CONNECTION, not until the row appeared, and a 29-minute
    // Refresh did not end it. `idle-scope-live` phase 1 measured exactly that
    // on every run.
    // ❗ The race is ordinary, not exotic: the engine's first pass is due
    // immediately, and the watcher connects while that pass is still creating
    // INBOX's row.
    // ✅ So the push path retries the resolve — see `push_target` below, which
    // is where "until the row exists" finally became true.
    let mut inbox_id: Option<i64> = None;

    let mut backoff = BACKOFF_MIN;

    loop {
        if d.stop.load(Ordering::SeqCst) {
            return;
        }
        // ⚠ Park through the whole suspend, then reconnect. Reconnecting is not
        // optional: the socket we closed is gone, and the one the server had is
        // gone too whether or not we were tidy about it.
        if d.suspending.load(Ordering::SeqCst) {
            park(&d, PARK_TICK);
            continue;
        }

        if inbox_id.is_none() {
            let aid = account.id;
            // ⚠ The trait, in the narrowest scope that needs it: `Pooled::read`
            //   is `StoreAccess`'s, and importing it at module level would put
            //   `write` in scope on the watch thread too.
            use lm_sync::driver::StoreAccess as _;
            inbox_id = d
                .store
                .read(move |c| lm_sync::driver::mailbox_id(c, aid, WATCHED))
                .ok()
                .flatten();
        }
        let target = Target {
            account_id: account.id,
            mailbox_id: inbox_id.unwrap_or(lm_sync::engine::WHOLE_ACCOUNT),
        };

        match connect(&account, &d) {
            Ok(mut conn) => {
                // ⚠⚠ ON THE SUCCESS PATH ON PURPOSE, and it is a TRIPWIRE, not
                // a log line that happens to be useful. The first marker for
                // this feature was `IDLE on account`, which is emitted only
                // from the FAILURE branches below — so it proved the error
                // handling was linked and said nothing about the path that
                // matters. A needle on a path that only runs when the feature
                // is broken is the same shape as a check that answers a
                // different question than the reader thinks it asked.
                // ⚠ ASCII, and one line per CONNECT rather than per IDLE cycle
                // — a reconnect loop should be visible, a 29-minute refresh
                // should not be noise.
                eprintln!(
                    "lm-mail: IDLE watching account {} mailbox {WATCHED}",
                    account.id
                );
                // ⚠ Reported for the sidebar as well as the log — see
                // `crate::watch_health`. stderr is invisible to a user, and an
                // account whose push is permanently broken looked healthy in
                // every surface the product has until this line existed.
                // ⚠⚠ THE CALL THAT MAKES THE MARK REACHABLE, and it is
                // conditional on a TRANSITION rather than on this line running.
                // `watching` is called on every connect, including the first of
                // every launch and every reconnect after a suspend; pinging the
                // UI each time would have every account re-fetching
                // `account_status` on the watcher's reconnect rhythm.
                if crate::watch_health::watching(account.id) {
                    crate::sync_engine::notify_accounts_changed();
                }
                let cancelled = || interrupted(&d);
                let never_woken = || false;
                let mut tx_err = false;

                let stopped = lm_sync::watch::watch(
                    &mut conn,
                    WATCHED,
                    target,
                    d.limits,
                    &cancelled,
                    &never_woken,
                    &mut |t| {
                        // ⚠⚠ THE PRODUCER `Command::Push` WAS WAITING FOR. Its
                        // doc said "No producer yet" from the day the variant
                        // was added; this is it.
                        //
                        // ⚠ The target is re-decided HERE rather than trusted
                        // from the connect above, because the id may have
                        // arrived since. See `push_target`.
                        let aid = account.id;
                        let store = &d.store;
                        let t = push_target(t, &mut inbox_id, || {
                            use lm_sync::driver::StoreAccess as _;
                            store
                                .read(move |c| lm_sync::driver::mailbox_id(c, aid, WATCHED))
                                .ok()
                                .flatten()
                        });
                        if d.tx.send(Command::Push(t)).is_err() {
                            tx_err = true;
                        }
                    },
                );

                // ⚠ Explicit, not a drop. `logout` sends the command; letting
                // the connection fall out of scope closes the socket under a
                // server that is still in a dialogue with us.
                conn.logout();

                if tx_err {
                    // The engine is gone. Nothing to push to, so stop.
                    return;
                }
                match stopped {
                    // ⚠ A clean stop RESETS the backoff. A machine that
                    // suspends nightly would otherwise creep to the 15-minute
                    // ceiling over a week and take a quarter of an hour to
                    // start pushing after a resume.
                    Stopped::Cancelled | Stopped::Woken => backoff = BACKOFF_MIN,
                    Stopped::Failed(e) => {
                        eprintln!(
                            "lm-mail: IDLE on account {} stopped ({e}); retrying in {:?}",
                            account.id, backoff
                        );
                        if crate::watch_health::failed(account.id, e.to_string(), now_secs()) {
                            // ⚠ True exactly once per streak, on the failure
                            // that reaches `BROKEN_AFTER`. See the ⚠⚠ above.
                            crate::sync_engine::notify_accounts_changed();
                        }
                        park(&d, backoff);
                        backoff = (backoff * 2).min(BACKOFF_MAX);
                    }
                }
            }
            Err(e) => {
                eprintln!(
                    "lm-mail: IDLE on account {} could not connect ({e}); retrying in {:?}",
                    account.id, backoff
                );
                if crate::watch_health::failed(account.id, e.clone(), now_secs()) {
                    crate::sync_engine::notify_accounts_changed();
                }
                park(&d, backoff);
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}

/// Fetch the credential and open a connection — the pass path's two steps,
/// without the pool.
/// The mailbox a push should name, deciding it at PUSH time rather than at
/// connect time.
///
/// ⚠⚠ WHY THIS IS NOT JUST THE CACHED VALUE. The id is resolved once per
/// connect, and the watch loop never returns to that code while the connection
/// holds — so an account whose INBOX row did not exist at connect stayed
/// whole-account for the life of the connection. Measured by
/// `idle-scope-live` phase 1, which reports which way it went on every run.
///
/// ⚠ `resolve` is called ONLY while the id is unknown, which is the property
/// that keeps the original constraint intact: "an IDLE wake must cost no store
/// access". Once known it is never called again, and while unknown a push is
/// already the rare event.
fn push_target(
    t: Target,
    cached: &mut Option<i64>,
    resolve: impl FnOnce() -> Option<i64>,
) -> Target {
    if cached.is_none() {
        *cached = resolve();
    }
    match *cached {
        Some(id) => Target {
            account_id: t.account_id,
            mailbox_id: id,
        },
        // Still unknown: the honest under-claim, unchanged.
        None => t,
    }
}

#[cfg(test)]
mod push_target_tests {
    use super::*;

    fn whole(account_id: i64) -> Target {
        Target {
            account_id,
            mailbox_id: lm_sync::engine::WHOLE_ACCOUNT,
        }
    }

    /// The case the fix exists for: the row appeared after the watcher
    /// connected, and the very next push names it.
    #[test]
    fn a_row_that_appears_after_connect_is_used_by_the_next_push() {
        let mut cached = None;
        let t = push_target(whole(1), &mut cached, || Some(7));
        assert_eq!(t.mailbox_id, 7);
        assert_eq!(cached, Some(7), "the answer must be kept, not re-read");
    }

    /// ⚠ The constraint the original design was protecting: once known, the
    /// store is never touched again on the watch thread.
    #[test]
    fn a_known_id_does_not_touch_the_store() {
        let mut cached = Some(7);
        let t = push_target(whole(1), &mut cached, || {
            panic!("resolve must not be called once the id is known")
        });
        assert_eq!(t.mailbox_id, 7);
    }

    /// ⚠ And still unknown is still `WHOLE_ACCOUNT` — the under-claim is the
    /// honest answer for "I do not know", not a bug to be papered over with an
    /// invented row id.
    #[test]
    fn an_unresolvable_row_stays_whole_account() {
        let mut cached = None;
        let t = push_target(whole(3), &mut cached, || None);
        assert_eq!(t.mailbox_id, lm_sync::engine::WHOLE_ACCOUNT);
        assert_eq!(t.account_id, 3);
        assert_eq!(cached, None);
    }
}

fn connect(account: &Account, d: &WatchDeps) -> Result<ImapConnection, String> {
    let creds = d
        .creds
        .get()
        .map_err(|e| format!("no credential store: {e}"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|x| x.as_secs() as i64)
        .unwrap_or(0);

    // ⚠ The same `fetch_record` the pass uses, so 10 §2.3's refresh and its
    // auth-expired marking happen for a watcher too. A second, simpler fetch
    // here would be a path on which tokens never refresh.
    let record = lm_sync::driver::fetch_record(creds.as_ref(), account, &d.store, now)
        .map_err(|e| e.to_string())?;

    ImapConnection::open(
        &d.policy,
        d.tls.clone(),
        account,
        &record,
        // ⚠ The connect timeout, not the IDLE limit. A watcher that cannot
        // reach the server in 30 s is in the backoff's territory, not IDLE's.
        Duration::from_secs(30),
        now,
    )
    .map_err(|e| e.to_string())
}
