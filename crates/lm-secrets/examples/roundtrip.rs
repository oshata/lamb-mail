//! Store a credential in a REAL Secret Service and read it back.
//!
//! # Why this is an example and not a `#[test]`
//!
//! Because it cannot run here. Neither this machine nor any of the nine matrix
//! images has a Secret Service on the bus, so a test in `lm-secrets` would
//! exercise the `NoBackend` path and pass identically against a `put` that was
//! `unimplemented!()`. `packaging/keyring-matrix.sh` puts a real
//! `gnome-keyring` in front of this binary; that harness is the only evidence
//! that storage works at all.
//!
//! Prints one token on the last line of stdout for the harness to compare, and
//! a line per check on stderr so a failure says *which* check.
//!
//! ⚠ Every check has to be able to FAIL for its own reason. A single
//! "round trip ok" would pass with `delete` unimplemented, with `replace`
//! ignored, and with a missing handle reported as an error.

use lm_secrets::Secret;
use lm_secrets::{Expiry, SecretRecord, SecretStore, StoreError};

/// A handle nothing else uses, so a stale item from a previous run cannot make
/// a broken `put` look like a working one.
const HANDLE: &str = "lm-mail-roundtrip-probe";
const OTHER: &str = "lm-mail-roundtrip-never-written";

macro_rules! check {
    ($ok:expr, $name:expr) => {
        if $ok {
            eprintln!("  ok   {}", $name);
        } else {
            eprintln!("  FAIL {}", $name);
            println!("roundtrip-fail:{}", $name);
            std::process::exit(1);
        }
    };
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // ⚠ Optional collection path — see `SecretStore::use_collection` for why
    // this exists and, more importantly, for what it does and does not prove.
    let want_collection = std::env::args().nth(1);

    let store = match SecretStore::open().await {
        Ok(mut s) => {
            if let Some(c) = &want_collection {
                eprintln!("  (using collection {c})");
                if let Err(e) = s.use_collection(c) {
                    eprintln!("bad collection argument: {e}");
                    println!("roundtrip-nobackend:bad-collection");
                    std::process::exit(2);
                }
            }
            s
        }
        Err(e) => {
            eprintln!("could not open the secret store: {e}");
            // Distinguished from a failed check: this is "there was nothing to
            // test against", which the harness scores differently from "the
            // code is wrong".
            println!(
                "roundtrip-nobackend:{}",
                match e {
                    StoreError::NoBackend(_) => "no-backend",
                    _ => "open-failed",
                }
            );
            std::process::exit(2);
        }
    };

    // Start from a known-clean state without assuming delete works — if it
    // does not, the checks below will catch it on their own terms.
    let _ = store.delete(HANDLE).await;

    // 1. A handle that was never written is None, not an error. This is the
    //    ordinary state of an unconfigured account; reporting it as a fault
    //    would make first run look broken.
    match store.get(OTHER).await {
        Ok(None) => check!(true, "missing-handle-is-none"),
        Ok(Some(_)) => check!(false, "missing-handle-is-none"),
        Err(e) => {
            eprintln!("    (error was: {e})");
            check!(false, "missing-handle-is-none")
        }
    }

    // 2. Password round trip.
    let pw = SecretRecord::Password {
        password: Secret::new(b"correct horse battery staple".to_vec()),
    };
    match store.put(HANDLE, &pw).await {
        Ok(()) => check!(true, "put-password"),
        Err(e) => {
            eprintln!("    (error was: {e})");
            check!(false, "put-password")
        }
    }
    match store.get(HANDLE).await {
        Ok(Some(SecretRecord::Password { password })) => {
            check!(
                password.expose() == b"correct horse battery staple",
                "password-bytes-survive"
            );
        }
        Ok(other) => {
            eprintln!("    (got {other:?})");
            check!(false, "password-bytes-survive")
        }
        Err(e) => {
            eprintln!("    (error was: {e})");
            check!(false, "password-bytes-survive")
        }
    }

    // 3. OAuth round trip — all three fields, individually. A bundle whose
    //    expiry survives but whose refresh token does not is the exact failure
    //    the bundle shape was chosen to prevent.
    let oauth = SecretRecord::OAuth {
        access: Secret::new(b"ya29.access-one".to_vec()),
        refresh: Secret::new(b"1//refresh-one".to_vec()),
        expires_at: 1_755_000_000,
    };
    if store.put(HANDLE, &oauth).await.is_err() {
        check!(false, "put-oauth");
    }
    check!(true, "put-oauth");

    match store.get(HANDLE).await {
        Ok(Some(SecretRecord::OAuth {
            access,
            refresh,
            expires_at,
        })) => {
            check!(access.expose() == b"ya29.access-one", "oauth-access");
            check!(refresh.expose() == b"1//refresh-one", "oauth-refresh");
            check!(expires_at == 1_755_000_000, "oauth-expiry");
        }
        Ok(other) => {
            eprintln!("    (got {other:?})");
            check!(false, "oauth-round-trip")
        }
        Err(e) => {
            eprintln!("    (error was: {e})");
            check!(false, "oauth-round-trip")
        }
    }

    // 4. ⚠⚠ REPLACE. This is the check that matters most, because the whole
    //    reason for the bundle shape is that a refresh is ONE atomic write.
    //    If `replace = true` were dropped, the provider would keep the old item
    //    alongside the new one and `get` would return whichever the search
    //    happened to list first — a refresh that appears to work and randomly
    //    serves a stale token.
    let refreshed = SecretRecord::OAuth {
        access: Secret::new(b"ya29.access-TWO".to_vec()),
        refresh: Secret::new(b"1//refresh-TWO".to_vec()),
        expires_at: 1_755_003_600,
    };
    if store.put(HANDLE, &refreshed).await.is_err() {
        check!(false, "put-replacement");
    }
    match store.get(HANDLE).await {
        Ok(Some(SecretRecord::OAuth {
            access,
            refresh,
            expires_at,
        })) => {
            check!(access.expose() == b"ya29.access-TWO", "replace-access");
            check!(refresh.expose() == b"1//refresh-TWO", "replace-refresh");
            check!(expires_at == 1_755_003_600, "replace-expiry");
        }
        Ok(other) => {
            eprintln!("    (got {other:?})");
            check!(false, "replace-wins")
        }
        Err(e) => {
            eprintln!("    (error was: {e})");
            check!(false, "replace-wins")
        }
    }

    // 5. The expiry mirror agrees with what came back. The scheduler reads the
    //    mirror out of `accounts.state`; if it disagreed with the bundle, a
    //    token would be refreshed at the wrong time or not at all.
    match store.get(HANDLE).await {
        Ok(Some(r)) => check!(r.expiry() == Expiry::At(1_755_003_600), "expiry-mirror"),
        _ => check!(false, "expiry-mirror"),
    }

    // 6. Delete, then gone.
    if store.delete(HANDLE).await.is_err() {
        check!(false, "delete");
    }
    match store.get(HANDLE).await {
        Ok(None) => check!(true, "deleted-is-gone"),
        Ok(Some(_)) => check!(false, "deleted-is-gone"),
        Err(e) => {
            eprintln!("    (error was: {e})");
            check!(false, "deleted-is-gone")
        }
    }

    // 7. Deleting again is not an error — a retry after a partial failure must
    //    not report a fault for work already done.
    check!(store.delete(HANDLE).await.is_ok(), "delete-is-idempotent");

    println!("roundtrip-ok");
}
