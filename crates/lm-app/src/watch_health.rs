//! Whether 04 §2.5's IDLE watchers are actually working, for the sidebar.
//!
//! # ⚠⚠ Why this is not `AccountState::last_error`
//!
//! That was the obvious place and it is the wrong one, for a reason that is
//! visible in the UI rather than arguable: `AccountError.tsx` renders `detail`
//! as **"Reported by the provider: <code>…</code>"**. An IDLE socket that died
//! is not something the provider reported, and putting it there would attribute
//! our own network failure to the server on the exact screen a user opens to
//! find out what went wrong.
//!
//! ⚠ It would also break an invariant `account_status`'s header documents:
//! `last_error` has ONE writer (`Account::set_auth_expired`, `NeedsReconsent`
//! only). The sidebar's red dot is currently safe *because that field is empty*
//! for everything else — so a second writer silently changes what the dot
//! means. That comment was itself corrected in `b2dae60` for saying the
//! opposite; this module exists so it does not have to be corrected again.
//!
//! # ⚠ Why in memory and not in the store
//!
//! A watcher failure is ephemeral and process-local. Persisting it would
//! survive a restart that fixed it — a confident, stale claim of exactly the
//! kind this tree keeps removing — and it would put an `lm-app` concern into
//! `lm-sync`'s `AccountState`.
//! ⚠ The cost, stated: nothing is known about push health until a watcher has
//! run once in THIS process. An account with no entry reports healthy, because
//! "we have not looked" and "it is broken" are different and only one of them
//! should light anything up.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

/// ⚠⚠ TWO consecutive failures, not one, and this is the anti-flap rule.
/// `crate::watcher`'s backoff starts at 5 s, so a single blip — a server
/// bouncing, a laptop changing networks — would otherwise light an indicator
/// for five seconds every time. A watcher that failed, retried, and failed
/// again is not a blip.
/// ⚠ It is a COUNT, not a duration, so it scales with the backoff instead of
/// racing it: by the second failure the supervisor is already waiting 10 s.
const BROKEN_AFTER: u32 = 2;

/// What is known about one account's watcher.
#[derive(Debug, Clone, Default)]
pub struct Health {
    /// Consecutive failures since the last successful watch.
    pub failures: u32,
    /// The most recent failure, if any.
    pub detail: Option<String>,
    /// When the current failing streak began, epoch seconds.
    ///
    /// ⚠ FIRST of the streak, not latest — the same rule
    /// `Account::set_auth_expired` follows for `auth_expired_at`, so "failing
    /// since" does not creep forward every time it is looked at.
    pub since: Option<i64>,
}

impl Health {
    /// ⚠ Not `failures > 0`. See [`BROKEN_AFTER`].
    pub fn is_broken(&self) -> bool {
        self.failures >= BROKEN_AFTER
    }
}

fn table() -> &'static Mutex<BTreeMap<i64, Health>> {
    static T: OnceLock<Mutex<BTreeMap<i64, Health>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// A watcher connected and is watching. Clears any failing streak.
///
/// Returns **true when [`Health::is_broken`] CHANGED**, which is the caller's
/// cue to tell the UI to re-ask.
///
/// ⚠⚠ A TRANSITION, not "something happened". A watcher that fails every 5 s
/// calls [`failed`] forever, and a notification per call would have the sidebar
/// re-running `account_status` on a timer nobody chose — a poll wearing an
/// event's clothes. `false` here means the answer the UI already has is still
/// the right one.
pub fn watching(account_id: i64) -> bool {
    let mut t = table().lock().unwrap_or_else(|e| e.into_inner());
    let was = t.get(&account_id).map(|h| h.is_broken()).unwrap_or(false);
    t.insert(account_id, Health::default());
    // Now healthy by construction, so the state changed iff it was broken.
    was
}

/// A watcher failed. `now` is the caller's clock, for the reason
/// `Credentials::fetch` gives: a second clock is one nothing outside can
/// reconcile.
///
/// Returns **true when [`Health::is_broken`] CHANGED** — see [`watching`].
/// ⚠ For a failing watcher that is true exactly ONCE, on the failure that
/// reaches [`BROKEN_AFTER`]; the third and hundredth failures change nothing a
/// user can see and must not wake the UI.
pub fn failed(account_id: i64, detail: String, now: i64) -> bool {
    let mut t = table().lock().unwrap_or_else(|e| e.into_inner());
    let h = t.entry(account_id).or_default();
    let was = h.is_broken();
    h.failures = h.failures.saturating_add(1);
    h.detail = Some(detail);
    // ⚠ Only on the FIRST failure of a streak — see `Health::since`.
    if h.since.is_none() {
        h.since = Some(now);
    }
    h.is_broken() != was
}

/// Everything known right now. ⚠ A COPY: the sidebar must not hold this lock
/// while it renders, and a watcher must not wait on the sidebar to report a
/// failure.
pub fn snapshot() -> BTreeMap<i64, Health> {
    table().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
static TEST_GUARD: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub fn reset_for_test() {
    table().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Acquires the process-wide test lock and clears the watcher table.
/// Tests in other modules (`account_status`) must hold this guard whenever
/// exercising watcher failure reporting in parallel with `cargo test`.
#[cfg(test)]
pub fn lock_for_test() -> std::sync::MutexGuard<'static, ()> {
    let g = TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    reset_for_test();
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locked() -> std::sync::MutexGuard<'static, ()> {
        lock_for_test()
    }

    #[test]
    fn an_account_nobody_has_watched_is_not_broken() {
        let _g = locked();
        // ⚠⚠ "We have not looked" must not light an indicator. Reporting broken
        // here would make every account broken for the first second of every
        // launch, which teaches the user to ignore it.
        assert!(!snapshot().contains_key(&1));
    }

    #[test]
    fn one_failure_is_not_broken_yet() {
        let _g = locked();
        failed(1, "connection refused".into(), 100);
        let s = snapshot();
        let h = s.get(&1).expect("recorded");
        assert_eq!(h.failures, 1);
        assert!(
            !h.is_broken(),
            "a single blip must not report broken — the supervisor retries in 5s"
        );
    }

    #[test]
    fn two_consecutive_failures_are_broken() {
        let _g = locked();
        failed(1, "connection refused".into(), 100);
        failed(1, "connection refused again".into(), 130);
        let s = snapshot();
        let h = s.get(&1).expect("recorded");
        assert!(h.is_broken(), "failed, retried, failed again is not a blip");
        assert_eq!(h.detail.as_deref(), Some("connection refused again"));
    }

    #[test]
    fn since_is_the_first_failure_of_the_streak_not_the_latest() {
        let _g = locked();
        failed(1, "a".into(), 100);
        failed(1, "b".into(), 130);
        failed(1, "c".into(), 900);
        assert_eq!(
            snapshot().get(&1).unwrap().since,
            Some(100),
            "'failing since' must not creep forward every time it is looked at"
        );
    }

    #[test]
    fn watching_clears_the_streak() {
        let _g = locked();
        failed(1, "a".into(), 100);
        failed(1, "b".into(), 130);
        assert!(snapshot().get(&1).unwrap().is_broken());
        watching(1);
        let s = snapshot();
        let h = s.get(&1).expect("still tracked");
        assert_eq!(h.failures, 0);
        assert!(!h.is_broken(), "a reconnect must clear it");
        assert_eq!(
            h.detail, None,
            "a stale reason beside a working watcher is a lie"
        );
        assert_eq!(h.since, None);
    }

    // ⚠⚠ THESE THREE ARE ABOUT THE NOTIFICATION, NOT THE HEALTH. The indicator
    // was correct, rendered, and unreachable for a whole session because
    // nothing re-asked; a returned `bool` nobody asserts on would be the same
    // mistake with a smaller blast radius.

    #[test]
    fn the_failure_that_crosses_the_threshold_is_the_only_one_that_notifies() {
        let _g = locked();
        assert!(!failed(1, "a".into(), 100), "one failure is not yet broken");
        assert!(
            failed(1, "b".into(), 130),
            "the second crosses BROKEN_AFTER"
        );
        assert!(
            !failed(1, "c".into(), 160),
            "already broken — a re-notify per retry is a poll wearing an event's clothes"
        );
        assert!(!failed(1, "d".into(), 190));
    }

    #[test]
    fn a_reconnect_notifies_only_if_it_was_broken() {
        let _g = locked();
        failed(1, "a".into(), 100);
        assert!(
            !watching(1),
            "recovering from ONE failure changes nothing the sidebar drew"
        );
        failed(1, "a".into(), 100);
        failed(1, "b".into(), 130);
        assert!(watching(1), "broken -> healthy must clear the mark");
        assert!(!watching(1), "and a healthy watcher reconnecting must not");
    }

    #[test]
    fn a_first_ever_watch_does_not_notify() {
        let _g = locked();
        // ⚠ The launch case. Every account calls `watching` on its first
        // connect, and a notification each would have N accounts re-fetching
        // `account_status` at startup for a mark none of them carry.
        assert!(!watching(7));
    }

    #[test]
    fn accounts_do_not_share_health() {
        let _g = locked();
        failed(1, "a".into(), 100);
        failed(1, "b".into(), 100);
        failed(2, "c".into(), 100);
        let s = snapshot();
        assert!(s.get(&1).unwrap().is_broken());
        assert!(!s.get(&2).unwrap().is_broken(), "account 2 failed once");
    }
}
