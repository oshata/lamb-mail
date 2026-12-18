//! 10 §2.3's refresh, and the serialisation it requires.
//!
//! > *"Refresh happens 5 minutes before expiry, **serialised per account so
//! > concurrent requests do not race and burn a single-use refresh token**."*
//!
//! ⚠⚠ **THAT CLAUSE IS THE WHOLE MODULE, AND A LOCK ALONE DOES NOT SATISFY
//! IT.** Two callers can both read a record, both see it is due, and then queue
//! on the lock — the first refreshes and writes, and the second wakes up
//! holding a refresh token the provider has just rotated away. It redeems it,
//! gets `invalid_grant`, and the account needs re-consent. The lock made the
//! writes orderly and changed nothing about the outcome.
//!
//! **So the record is loaded INSIDE the lock and the due-check is re-run
//! there.** The second caller then finds a fresh token and returns it.
//! `two_racing_callers_refresh_once` is that test, and `perturb-oauth` R1 moves
//! the load back outside the lock.
//!
//! ⚠ The refresh operation is a closure rather than a call into [`crate::refresh`]
//! directly, so the concurrency above can be proven **without a network**. The
//! real caller passes `|s| crate::refresh(http, provider, s, now)`.

use lm_secrets::{Secret, SecretRecord};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::{refresh_due, OauthError};

/// What [`Refresher::ensure_fresh`] can fail with.
///
/// ⚠⚠ Generic over the LOADER's error so the caller's own distinctions survive.
/// `lm-app`'s loader separates a locked keyring (retry) from a missing
/// credential (the user must act); collapsing both into a string here made the
/// second indistinguishable from the first, and an account in that state is
/// retried once per interval for ever — the lockout 10 §2.3 forbids, arrived at
/// through an error type.
#[derive(Debug)]
pub enum EnsureError<E> {
    Load(E),
    Save(String),
    Refresh(OauthError),
}

impl<E: std::fmt::Display> std::fmt::Display for EnsureError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnsureError::Load(e) => write!(f, "{e}"),
            EnsureError::Save(e) => write!(f, "storing the refreshed token: {e}"),
            EnsureError::Refresh(e) => write!(f, "{e}"),
        }
    }
}

/// Per-account serialisation for refreshes.
///
/// ⚠ Keyed on the **secret handle**, which is what `accounts.secret_handle`
/// stores and what every caller already has. Keying on an account row id would
/// work equally well until two rows share a handle, which nothing forbids.
#[derive(Default)]
pub struct Refresher {
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl Refresher {
    pub fn new() -> Self {
        Self::default()
    }

    /// The lock for one account, created on first use.
    ///
    /// ⚠ The outer mutex is held only to look up the inner one. Holding it
    /// across the refresh would serialise **every** account behind whichever
    /// one is talking to a provider — the head-of-line stall `lm_sync::engine`
    /// already had to fix once, in a different queue.
    fn lock_for(&self, handle: &str) -> Arc<Mutex<()>> {
        let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(handle.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Return a usable credential, refreshing first if 10 §2.3 says it is time.
    ///
    /// ⚠⚠ `load` is called **inside** the lock — see the module docs. Moving it
    /// out is the defect the whole clause exists to prevent, and it is
    /// invisible in single-threaded use.
    ///
    /// ⚠ A non-OAuth record is returned untouched. A password has no expiry and
    /// [`SecretRecord::expiry`] already says so; treating "not OAuth" as an
    /// error here would make every password account fail the moment this is
    /// wired in.
    pub fn ensure_fresh<E, L, S, R>(
        &self,
        handle: &str,
        now: i64,
        load: L,
        save: S,
        do_refresh: R,
    ) -> Result<SecretRecord, EnsureError<E>>
    where
        L: Fn() -> Result<SecretRecord, E>,
        S: Fn(&SecretRecord) -> Result<(), String>,
        R: Fn(&Secret) -> Result<SecretRecord, OauthError>,
    {
        let lock = self.lock_for(handle);
        // ⚠ `into_inner` on a poisoned lock rather than a panic: a previous
        // caller panicking mid-refresh must not make every later sign-in fail
        // forever. The data behind this lock is `()` — there is no invariant a
        // poisoned lock could be protecting.
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());

        // ⚠⚠ THE LOAD ERROR IS RETURNED UNCHANGED, and that is why this
        // function is generic over it. Flattening it into a string here cost a
        // real defect before it shipped: `lm-app`'s loader distinguishes "the
        // keyring is locked" (retry) from "no credential is stored" (the user
        // must act), and a collapsed error made the second look like the first
        // — an account retried once per interval, for ever, which is exactly
        // the lockout 10 §2.3 forbids.
        let record = load().map_err(EnsureError::Load)?;
        let SecretRecord::OAuth {
            refresh,
            expires_at,
            ..
        } = &record
        else {
            return Ok(record);
        };
        if !refresh_due(*expires_at, now) {
            return Ok(record);
        }

        let fresh = do_refresh(refresh).map_err(EnsureError::Refresh)?;
        // ⚠⚠ SAVED BEFORE IT IS RETURNED, and a save failure is FATAL to this
        // call. Returning a token that was never stored means the next pass
        // reads the OLD record, finds it due, and redeems a refresh token the
        // provider has already rotated — the same burnt-token outcome, arrived
        // at from the other side.
        save(&fresh).map_err(EnsureError::Save)?;
        Ok(fresh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn oauth(expires_at: i64, refresh: &str) -> SecretRecord {
        SecretRecord::OAuth {
            access: Secret::new(b"access".to_vec()),
            refresh: Secret::new(refresh.as_bytes().to_vec()),
            expires_at,
        }
    }

    const NOW: i64 = 1_787_000_000;

    #[test]
    fn a_token_that_is_not_due_is_returned_without_a_refresh() {
        let r = Refresher::new();
        let calls = AtomicUsize::new(0);
        let got = r
            .ensure_fresh(
                "h",
                NOW,
                || Ok::<_, String>(oauth(NOW + 3600, "rt")),
                |_| Ok(()),
                |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(oauth(NOW + 7200, "rt2"))
                },
            )
            .expect("fresh");
        assert_eq!(calls.load(Ordering::SeqCst), 0, "nothing was due");
        match got {
            SecretRecord::OAuth { expires_at, .. } => assert_eq!(expires_at, NOW + 3600),
            other => panic!("{other:?}"),
        }
    }

    /// ⚠ 10 §2.3's margin, from the other side: a token still valid for four
    /// minutes IS due, and one valid for six is not.
    #[test]
    fn a_token_inside_the_margin_is_refreshed_and_stored() {
        let r = Refresher::new();
        let saved = Mutex::new(Vec::new());
        let got = r
            .ensure_fresh(
                "h",
                NOW,
                || Ok::<_, String>(oauth(NOW + 60, "rt")),
                |rec| {
                    saved.lock().unwrap().push(format!("{rec:?}"));
                    Ok(())
                },
                |_| Ok(oauth(NOW + 3600, "rt2")),
            )
            .expect("fresh");
        match got {
            SecretRecord::OAuth { expires_at, .. } => assert_eq!(expires_at, NOW + 3600),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            saved.lock().unwrap().len(),
            1,
            "the new bundle must be stored, or the next pass redeems a rotated token"
        );
    }

    /// ⚠⚠ **THE CLAUSE, TESTED.** Two callers both find the token due and both
    /// queue on the lock. Loading INSIDE the lock is what makes the second one
    /// see the first one's result; loading outside gives two refreshes, and the
    /// second redeems a token the provider has already rotated away.
    #[test]
    fn two_racing_callers_refresh_once() {
        let r = Arc::new(Refresher::new());
        // The stored record, shared: refreshing REPLACES it.
        let store = Arc::new(Mutex::new(oauth(NOW + 60, "rt")));
        let refreshes = Arc::new(AtomicUsize::new(0));
        // ⚠ A barrier, so both threads are past the due-check before either
        // takes the lock. Without it the test can pass by the threads simply
        // not overlapping, which is the vacuous-green shape this file is full
        // of warnings about.
        let gate = Arc::new(std::sync::Barrier::new(2));

        let handles: Vec<_> = (0..2)
            .map(|_| {
                let (r, store, refreshes, gate) =
                    (r.clone(), store.clone(), refreshes.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    r.ensure_fresh(
                        "same-account",
                        NOW,
                        || Ok::<_, String>(store.lock().unwrap().clone()),
                        |rec| {
                            *store.lock().unwrap() = rec.clone();
                            Ok(())
                        },
                        |_| {
                            refreshes.fetch_add(1, Ordering::SeqCst);
                            Ok(oauth(NOW + 3600, "rotated"))
                        },
                    )
                    .map(|_| ())
                })
            })
            .collect();
        for h in handles {
            h.join().expect("thread").expect("ensure_fresh");
        }

        assert_eq!(
            refreshes.load(Ordering::SeqCst),
            1,
            "the refresh token was redeemed twice — the second call burnt it"
        );
    }

    /// ⚠ Different accounts must NOT serialise against each other. Holding one
    /// lock for all of them is the head-of-line stall `lm_sync::engine` had to
    /// fix once already, in a different queue.
    #[test]
    fn different_accounts_do_not_block_each_other() {
        let r = Arc::new(Refresher::new());
        let started = Arc::new(std::sync::Barrier::new(2));
        // Each thread refreshes a DIFFERENT handle and waits inside the refresh
        // for the other to arrive. If the two share a lock this deadlocks, so
        // the bound is the test finishing at all.
        let handles: Vec<_> = ["a", "b"]
            .iter()
            .map(|h| {
                let (r, started, h) = (r.clone(), started.clone(), h.to_string());
                std::thread::spawn(move || {
                    r.ensure_fresh(
                        &h,
                        NOW,
                        || Ok::<_, String>(oauth(NOW, "rt")),
                        |_| Ok(()),
                        |_| {
                            started.wait();
                            Ok(oauth(NOW + 3600, "rt2"))
                        },
                    )
                    .map(|_| ())
                })
            })
            .collect();
        for x in handles {
            x.join().expect("thread").expect("ensure_fresh");
        }
    }

    /// ⚠ A password has no expiry. Treating "not OAuth" as an error would make
    /// every password account fail the moment this is wired in.
    #[test]
    fn a_password_record_passes_through_untouched() {
        let r = Refresher::new();
        let got = r
            .ensure_fresh(
                "h",
                NOW,
                || {
                    Ok::<_, String>(SecretRecord::Password {
                        password: Secret::new(b"pw".to_vec()),
                    })
                },
                |_| panic!("a password must never be saved by a refresh"),
                |_| panic!("a password must never be refreshed"),
            )
            .expect("passthrough");
        assert!(matches!(got, SecretRecord::Password { .. }));
    }

    /// ⚠⚠ A save failure is FATAL. Returning a token that was never stored
    /// means the next pass reads the OLD record, finds it due, and redeems a
    /// refresh token the provider has already rotated.
    #[test]
    fn a_failed_save_fails_the_call_rather_than_returning_an_unstored_token() {
        let r = Refresher::new();
        let e = r
            .ensure_fresh(
                "h",
                NOW,
                || Ok::<_, String>(oauth(NOW, "rt")),
                |_| Err("keyring is locked".into()),
                |_| Ok(oauth(NOW + 3600, "rt2")),
            )
            .expect_err("a save failure must fail the call");
        assert!(
            matches!(e, EnsureError::Save(ref m) if m.contains("keyring")),
            "a save failure must be distinguishable from a load failure: {e:?}"
        );
    }
}
