//! One [`RefreshingCredentials`] for the whole process, opened on first use.
//!
//! # ⚠⚠ Why this exists rather than each caller opening its own
//!
//! [`lm_oauth::Refresher`] serialises refreshes through a per-account lock, and
//! that lock lives *inside the instance*. Two instances therefore serialise
//! against nothing while looking exactly as though they do — the sync engine
//! and an IDLE watcher would refresh the same account concurrently, redeem the
//! same refresh token twice, and on a provider that rotates them the second
//! redemption invalidates the first. 10 §2.3's locking is the thing being
//! protected here, not the cost of opening a keyring.
//!
//! # ⚠ Why it is LAZY
//!
//! `sync_engine`'s Runner already opened its credentials on the first pass, for
//! a stated reason: a machine with no Secret Service — which is every one of
//! the nine support-matrix images — should not pay for a D-Bus round trip at
//! launch, nor be told about a failure in a feature it may not use. Making this
//! eager to hand watchers a credential at startup would have undone that for
//! every launch with an account configured. So it opens on whichever caller
//! needs it first, on that caller's thread.
//!
//! ⚠ The lock is held only across the OPEN, never across a `fetch`. Holding it
//! for a fetch would serialise every account behind whichever one is talking to
//! a provider — the head-of-line stall `Refresher::lock_for` documents having
//! had to avoid, one layer out.

use std::sync::{Arc, Mutex};

use crate::refreshing_creds::RefreshingCredentials;

pub struct SharedCredentials {
    inner: Mutex<Option<Arc<RefreshingCredentials>>>,
    policy: lm_policy::EgressPolicy,
}

impl SharedCredentials {
    /// ⚠ The policy is taken here and CLONED into the wrapper, so a refresh is
    /// checked against the same allowlist as the mail connection. Building a
    /// second, more permissive one is the bypass 10 §5 exists to prevent.
    pub fn new(policy: lm_policy::EgressPolicy) -> Self {
        SharedCredentials {
            inner: Mutex::new(None),
            policy,
        }
    }

    /// The shared instance, opening it if this is the first call.
    ///
    /// ⚠⚠ A FAILURE IS NOT CACHED. A locked keyring and a down D-Bus both
    /// recover, and remembering the first failure would mean an account that
    /// never works again until the app restarts — the shape 10 §2.3 calls a
    /// lockout. The cost of retrying is one D-Bus round trip on a path that is
    /// already backing off.
    pub fn get(&self) -> Result<Arc<RefreshingCredentials>, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.as_ref() {
            return Ok(c.clone());
        }
        let opened = lm_sync::driver::KeyringCredentials::open()
            .and_then(|k| RefreshingCredentials::new(k, self.policy.clone()))?;
        let arc = Arc::new(opened);
        *guard = Some(arc.clone());
        Ok(arc)
    }

    /// Whether the store has been opened yet — for the Runner, which must not
    /// force an open just to find out.
    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_opened_until_something_asks() {
        // ⚠ The property `sync_engine`'s lazy `creds` had and this must not
        // lose: constructing costs no D-Bus round trip.
        let s = SharedCredentials::new(lm_policy::EgressPolicy::new(
            lm_policy::EgressMode::Configured,
        ));
        assert!(!s.is_open(), "constructing must not open a keyring");
    }
}
