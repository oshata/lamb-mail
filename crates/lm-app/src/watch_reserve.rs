//! Which accounts currently have a watcher holding a connection OUTSIDE the
//! pool — 04 §2.1's ceiling, as a live fact rather than a launch-time constant.
//!
//! # ⚠⚠ What this replaced, and what was actually wrong with it
//!
//! `sync_engine::Runner` held `pool_ceiling` as a single `usize`
//! computed once at startup and applied to EVERY account's pool. Its own
//! comment said so: *"including one whose watcher thread failed to spawn or has
//! since exited"*. `spawn_all` reports a spawn failure and carries on, so that
//! account polls for the life of the process with one slot fewer than it is
//! entitled to, to leave room for a watcher that does not exist.
//!
//! # ❗❗ The absence HANDOFF named is NOT the one that was observable
//!
//! `lm_sync::watch`'s header asks for the reservation to be released when a
//! watcher gives up permanently — *"the `tx_err` return in `lm-app`'s
//! `supervise`"*. Read before building: `supervise` has exactly two permanent
//! exits, the `stop` flag and `tx_err`, and **both mean the engine is already
//! gone**. `d.tx`'s only receiver is `ChannelTicker::new(rx)`, constructed
//! inside the engine thread, and the `Runner` — with every pool in it — is
//! moved into that same closure. So a release on `tx_err`, done literally,
//! frees a slot on a pool being dropped in the same instant. It cannot be
//! observed, and a fix nothing can observe is a claim, not a change.
//!
//! ⚠ It is still built here, because correct-by-construction costs nothing
//! extra once the registry exists and the next person to give `supervise` a
//! third exit should not have to rediscover any of this.
//!
//! # ⚠⚠ WHY A GENERATION AND NOT JUST AN ACCOUNT ID
//!
//! `sync_engine::start_or_restart` shuts the old engine down and spawns fresh
//! watchers **without joining the old threads** — `spawn_all` says outright that
//! it "returns nothing to join". So an old and a new watcher for the SAME
//! account id overlap by construction, and a registry keyed on the id alone
//! would let the exiting old one release the live new one's reservation. That
//! release would look correct in every log and be wrong.
//! ❗ A ticket only releases what it still holds.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// One watcher's claim on one account's out-of-pool connection.
///
/// ⚠ `Copy`, and deliberately inert: holding one does not keep the reservation
/// alive and dropping one does not end it. [`Reservation`] is the thing with a
/// lifetime; this is the identity it releases with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket {
    account_id: i64,
    generation: u64,
}

/// account id -> the generation currently holding the reservation.
fn table() -> &'static Mutex<BTreeMap<i64, u64>> {
    static T: OnceLock<Mutex<BTreeMap<i64, u64>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// ⚠ Process-wide and monotonic, not per-account. A per-account counter would
/// be enough for correctness and would make two tickets from different accounts
/// compare equal on `generation`, which is a footgun for the next person to add
/// a lookup keyed the other way round.
fn next_generation() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::SeqCst)
}

/// Claim the account's out-of-pool slot. Any earlier claim is superseded.
pub fn reserve(account_id: i64) -> Ticket {
    let generation = next_generation();
    table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(account_id, generation);
    Ticket {
        account_id,
        generation,
    }
}

/// Give the slot back, **only if this ticket still holds it**.
///
/// Returns true when something was actually released — false means a newer
/// watcher has taken over and this call correctly did nothing.
pub fn release(t: Ticket) -> bool {
    let mut g = table().lock().unwrap_or_else(|e| e.into_inner());
    match g.get(&t.account_id) {
        Some(&held) if held == t.generation => {
            g.remove(&t.account_id);
            true
        }
        _ => false,
    }
}

/// Is a watcher holding a connection for this account right now?
///
/// ⚠ Asked once per pass by the Runner rather than cached, because the whole
/// point is that the answer changes while the process runs.
pub fn reserved(account_id: i64) -> bool {
    table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&account_id)
}

/// A reservation that ends when it is dropped.
///
/// ⚠⚠ A GUARD RATHER THAN A CALL AT EACH `return`, and that is the difference
/// between covering the exits somebody remembered and covering the exits. It
/// releases on the `stop` return, on the `tx_err` return, and on a PANIC in the
/// watcher thread — which no explicit call at a return site can do.
pub struct Reservation(Option<Ticket>);

impl Reservation {
    /// ⚠ Taken by `spawn_all` in the PARENT thread and moved into the closure,
    /// not taken inside `supervise`. A reservation created on the new thread
    /// would leave a window — between the spawn returning and the thread being
    /// scheduled — in which a pass sees no reservation and widens the pool for
    /// an account that is about to have a watcher.
    pub fn hold(ticket: Ticket) -> Self {
        Reservation(Some(ticket))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            release(t);
        }
    }
}

#[cfg(test)]
fn reset_for_test() {
    table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// ⚠⚠ SHARED WITH `sync_engine`'s TESTS, and that is the point of it being
/// here rather than a private `static` in each test module. The table is
/// process-global, so two test modules touching it are serialised by ONE mutex
/// or by nothing — and "nothing" means a test about a connection ceiling that
/// fails once a week on cargo's scheduling.
#[cfg(test)]
pub fn locked_for_test() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: Mutex<()> = Mutex::new(());
    let g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
    reset_for_test();
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    // ⚠ One process-global table, so these serialise behind a mutex rather than
    // trusting cargo's scheduling — the same rule `watch_health`'s tests follow.
    use super::locked_for_test as locked;

    #[test]
    fn an_account_with_no_watcher_holds_nothing() {
        let _g = locked();
        // ⚠⚠ THE CASE THAT WAS LIVE AND WRONG. `spawn_all` reports a failed
        // spawn and carries on; that account had its pool tightened anyway, for
        // the whole life of the process, to leave room for nothing.
        assert!(!reserved(1));
    }

    #[test]
    fn a_reservation_is_held_until_it_is_dropped() {
        let _g = locked();
        {
            let _r = Reservation::hold(reserve(1));
            assert!(reserved(1));
        }
        assert!(!reserved(1), "the guard must release on drop");
    }

    #[test]
    fn accounts_do_not_share_a_reservation() {
        let _g = locked();
        let _r = Reservation::hold(reserve(1));
        assert!(reserved(1));
        assert!(!reserved(2), "account 2 has no watcher");
    }

    #[test]
    fn releasing_twice_releases_once() {
        let _g = locked();
        let t = reserve(1);
        assert!(release(t));
        assert!(!release(t), "the second call has nothing to give back");
    }

    // ⚠⚠ THE RESTART RACE, WHICH IS THE WHOLE REASON FOR THE GENERATION.
    // `start_or_restart` does not join the old watcher threads, so the old and
    // the new watcher for one account are alive at the same time.
    #[test]
    fn an_old_watcher_exiting_does_not_release_the_new_ones_reservation() {
        let _g = locked();
        let old = reserve(7);
        let new = reserve(7);
        assert!(
            !release(old),
            "the old watcher must not hand back a slot the new one is using"
        );
        assert!(reserved(7), "the account still has a live watcher");
        assert!(release(new), "and the new one still can");
        assert!(!reserved(7));
    }

    #[test]
    fn the_guard_obeys_the_same_rule() {
        let _g = locked();
        let old = Reservation::hold(reserve(7));
        let _new = Reservation::hold(reserve(7));
        drop(old);
        assert!(
            reserved(7),
            "dropping the superseded guard must not widen a watched account's pool"
        );
    }

    #[test]
    fn a_panicking_watcher_gives_its_slot_back() {
        let _g = locked();
        // ⚠ The exit no explicit call at a `return` can cover. Not reachable
        // through `supervise` today; it is reachable through `unwrap` tomorrow.
        let r = std::panic::catch_unwind(|| {
            let _held = Reservation::hold(reserve(3));
            assert!(reserved(3));
            panic!("the watcher thread died");
        });
        assert!(r.is_err(), "the panic must actually have happened");
        assert!(!reserved(3), "a dead watcher holds nothing");
    }
}
