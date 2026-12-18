//! Secrets — [10 §2](../../../docs/10-security-privacy.md).
//!
//! 10 §2.1 specifies two backends: Secret Service over D-Bus, and an encrypted
//! `age` vault when no Secret Service exists. **One of the two now exists.**
//!
//! 1. **The type discipline** (§2.2) — [`Secret`], which cannot be logged or
//!    serialised because the code to do it does not exist.
//! 2. **The capability probe** (§2.1, and 11 §2.1's "launching on a system with
//!    no Secret Service must work") — [`probe_keyring`], answering *whether*
//!    there is a keyring.
//! 3. **The record shape** (§2.3) — [`record`], settled 2026-08-20.
//! 4. **The Secret Service backend** — [`store`], over `zbus` directly.
//!
//! ❗ **The encrypted `age` vault is still NOT built.** On a session with no
//! Secret Service, [`store::SecretStore::open`] fails and says so; launching
//! works, configuring an account does not. Named rather than glossed.
//!
//! ⚠ **This header said "This crate does not store anything yet, and that is
//! deliberate" and "the record shape genuinely is unknown today".** Both were
//! true until 2026-08-20 and are corrected here rather than deleted, because
//! the reasoning was right and was followed: the shape *was* decided with the
//! code that stores it rather than guessed ahead of it. What the old text
//! asked for — "a credential whose shape is known rather than guessed" — is
//! what [`record`] documents.
//!
//! **The answer to the question this file carried since session 7:** one handle
//! names a **bundle**, versioned, because 10 §2.3's serialised refresh needs the
//! access and refresh tokens to move together and one item makes that a single
//! atomic write. See [`record`] for the alternatives and why they lose.
//!
//! # Why the probe is a bus query and not `dlopen("libsecret")`
//!
//! Because the two disagree, and they disagree in a way that varies by
//! distribution. Measured 2026-08-12 across the nine support images:
//! `libsecret-1.so.0` is **present on `archlinux:latest`** and absent on the
//! other eight — while a Secret Service is on the bus for **none** of them.
//! A probe that loads the library and calls that "available" would report one
//! image differently from the other eight running the identical binary.
//!
//! That is the same shape as spike Finding 12, where `localeCompare` degraded
//! on one image because ICU data was missing. The library being installed says
//! nothing about a daemon being there to answer.

#![forbid(unsafe_code)]

pub mod record;
pub mod store;

pub use record::{
    decode as decode_record, encode as encode_record, Expiry, RecordError, SecretRecord,
    REFRESH_MARGIN_SECS,
};
pub use store::{BlockingSecretStore, SecretStore, StoreError, COLLECTION_ENV};

use std::fmt;
use std::time::Duration;

use zeroize::Zeroizing;

/// The well-known name a Secret Service provider claims.
const SECRET_SERVICE: &str = "org.freedesktop.secrets";

/// How long the probe may take before it is abandoned.
///
/// 11 §2.1 requires that launching without a Secret Service works. A bus that
/// accepts a connection and then never answers would otherwise hold up startup
/// indefinitely, which is the same user-visible failure as refusing to start.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

// ---------------------------------------------------------------------------
// §2.2 — secrets in memory
// ---------------------------------------------------------------------------

/// Bytes that must not be logged, serialised, or left in freed memory.
///
/// # What is enforced, and how
///
/// - **Wiped on drop.** The buffer is `Zeroizing`, so it is overwritten with
///   volatile writes the optimiser is not allowed to elide.
/// - **Cannot be printed.** `Debug` and `Display` are implemented by hand and
///   emit `[redacted]`. `{:?}` on a struct containing one is therefore safe by
///   construction rather than by reviewer attention — there is no derive that
///   could leak it, because the manual impl is the only one.
/// - **Cannot be serialised.** `serde::Serialize` is *not implemented*, and
///   must not be. This is what stops a secret reaching an IPC payload, a log
///   line, or a model prompt: not a rule someone has to remember, but the
///   absence of any code that could do it. 02 §5's IPC boundary is typed and
///   every command return type is `Serialize`, so a secret cannot appear in one
///   without a compile error.
///
/// # What is not enforced
///
/// The memory is **not** `mlock`ed, so it can reach swap. 10 §2.1 asks for that
/// on the vault's derived key, which does not exist yet; doing it needs `libc`
/// and `unsafe`, and this crate forbids `unsafe`. It belongs with the vault.
///
/// Reading the bytes requires [`Secret::expose`], named to be conspicuous at
/// call sites and in review.
#[derive(Clone)]
pub struct Secret(Zeroizing<Vec<u8>>);

impl Secret {
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Secret(Zeroizing::new(bytes.into()))
    }

    /// The bytes. Deliberately awkward to call.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for Secret {
    /// Consumes the `String`, so its allocation is the one that gets wiped
    /// rather than a copy left behind next to a zeroed duplicate.
    fn from(s: String) -> Self {
        Secret(Zeroizing::new(s.into_bytes()))
    }
}

/// `[redacted]`, always. See the type docs.
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

// ---------------------------------------------------------------------------
// §2.1 — is there a keyring?
// ---------------------------------------------------------------------------

/// What the session offers, as a capability rather than an error.
///
/// 11 §2.1: "`dlopen`'d optional libraries are probed at startup and their
/// absence is reported as a capability, not an error. Launching on a system with
/// no Secret Service must work." Every variant here is a working outcome; none
/// of them stops the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keyring {
    /// A provider owns the name right now.
    Available,
    /// No provider is running, but the bus can start one on demand. Treated as
    /// available: activation is what happens the first time we ask for an item.
    Activatable,
    /// The session bus answered, and there is no Secret Service on it. The
    /// common case on a minimal WM, and on all nine matrix images.
    Absent,
    /// There is no session bus at all — headless, or a container without one.
    NoSessionBus,
    /// The probe could not complete: it timed out, or the bus refused to talk.
    /// Distinct from [`Keyring::Absent`] because "we could not tell" and "we
    /// checked and there is none" warrant different diagnostics, even though
    /// both fall back to the vault.
    Unknown(String),
}

impl Keyring {
    /// Whether credentials can go to the OS keyring.
    pub fn is_available(&self) -> bool {
        matches!(self, Keyring::Available | Keyring::Activatable)
    }

    /// Where a credential would be stored if there were one.
    ///
    /// Never fails: 10 §2.1's "never a fallback: plaintext on disk" holds
    /// because the only alternative offered is the encrypted vault.
    pub fn backend(&self) -> Backend {
        if self.is_available() {
            Backend::SecretService
        } else {
            Backend::EncryptedVault
        }
    }

    /// Short, stable token for the self-test verdict and diagnostics.
    pub fn as_str(&self) -> &'static str {
        match self {
            Keyring::Available => "available",
            Keyring::Activatable => "activatable",
            Keyring::Absent => "absent",
            Keyring::NoSessionBus => "no-session-bus",
            Keyring::Unknown(_) => "unknown",
        }
    }
}

/// Which backend a credential would use. Neither is implemented yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    SecretService,
    EncryptedVault,
}

impl Backend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Backend::SecretService => "secret-service",
            Backend::EncryptedVault => "encrypted-vault",
        }
    }
}

/// Asks the session bus whether a Secret Service is there.
///
/// Runs on its own thread with its own current-thread runtime, and is abandoned
/// after `PROBE_TIMEOUT`.
///
/// # Why not the application's runtime
///
/// Because the caller is a synchronous startup path and this must be bounded.
/// Blocking on the app's runtime from inside one of its own workers panics, and
/// "am I currently on a runtime thread" is not a question a startup probe should
/// have to answer correctly on every call path. A thread that is created, answers
/// one question, and exits is contained and cannot deadlock against anything.
///
/// This is a second *runtime instance*, not a second executor — 02 §4's concern
/// is a library bringing a rival scheduler (which is why zbus's `async-io`
/// default is off), not a short-lived tokio runtime for one call.
pub fn probe_keyring() -> Keyring {
    probe_keyring_with_timeout(PROBE_TIMEOUT)
}

/// [`probe_keyring`] with an explicit deadline, so the timeout path is testable.
pub fn probe_keyring_with_timeout(timeout: Duration) -> Keyring {
    let (tx, rx) = std::sync::mpsc::channel();

    let worker = std::thread::Builder::new()
        .name("lm-secrets-probe".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(Keyring::Unknown(format!("no runtime for probe: {e}")));
                    return;
                }
            };
            let _ = tx.send(rt.block_on(probe()));
        });

    if let Err(e) = worker {
        return Keyring::Unknown(format!("could not spawn probe thread: {e}"));
    }

    match rx.recv_timeout(timeout) {
        Ok(k) => k,
        // The thread is left to finish and exit on its own. It holds nothing the
        // caller needs, and killing a thread mid-D-Bus is not possible anyway.
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => timed_out(timeout),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Keyring::Unknown("the probe thread stopped without answering".into())
        }
    }
}

/// A probe that ran out of time reports that it **could not tell**, never that
/// there is no keyring. The two lead to different diagnostics, and reporting the
/// second would make a broken probe look like an ordinary machine without a
/// keyring — a fault that hides itself.
fn timed_out(timeout: Duration) -> Keyring {
    let ms = timeout.as_millis();
    Keyring::Unknown(format!("the session bus did not answer within {ms}ms"))
}

pub(crate) async fn probe() -> Keyring {
    // A missing bus address is the ordinary headless case, not a fault. Checked
    // first so it is reported as itself rather than as a connection error.
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        // The address can also be implied by $XDG_RUNTIME_DIR/bus, so absence of
        // the variable alone is not conclusive — fall through and let the
        // connection attempt decide, but remember why if it fails.
        if !runtime_bus_socket_exists() {
            return Keyring::NoSessionBus;
        }
    }

    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(e) => return classify_connection_error(&e),
    };

    let dbus = match zbus::fdo::DBusProxy::new(&conn).await {
        Ok(d) => d,
        Err(e) => return Keyring::Unknown(format!("could not reach the bus daemon: {e}")),
    };

    let name = match zbus::names::BusName::try_from(SECRET_SERVICE) {
        Ok(n) => n,
        Err(e) => return Keyring::Unknown(format!("bad bus name: {e}")),
    };

    // Owned now?
    match dbus.name_has_owner(name).await {
        Ok(true) => return Keyring::Available,
        Ok(false) => {}
        Err(e) => return Keyring::Unknown(format!("NameHasOwner failed: {e}")),
    }

    // Not running, but startable on demand? This is the normal state of a
    // freshly-logged-in GNOME session before anything has asked for a secret,
    // so treating it as absent would be wrong.
    match dbus.list_activatable_names().await {
        Ok(names) => {
            if names.iter().any(|n| n.as_str() == SECRET_SERVICE) {
                Keyring::Activatable
            } else {
                Keyring::Absent
            }
        }
        Err(e) => Keyring::Unknown(format!("ListActivatableNames failed: {e}")),
    }
}

/// Whether the well-known per-user socket exists, for the case where
/// `DBUS_SESSION_BUS_ADDRESS` is unset but a bus is still reachable.
fn runtime_bus_socket_exists() -> bool {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|d| std::path::Path::new(&d).join("bus").exists())
        .unwrap_or(false)
}

/// A failed session connection is almost always "there is no bus", but it can
/// also be a bus that exists and refuses us. Both fall back to the vault; they
/// are distinguished so a bug report can tell them apart.
pub(crate) fn classify_connection_error(e: &zbus::Error) -> Keyring {
    let text = e.to_string();
    let no_bus = ["was not provided", "No such file or directory", "NotFound"]
        .iter()
        .any(|needle| text.contains(needle));
    if no_bus {
        Keyring::NoSessionBus
    } else {
        Keyring::Unknown(format!("session bus unreachable: {text}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- §2.2, the type discipline -----------------------------------------

    #[test]
    fn a_secret_never_prints_its_contents() {
        // The whole point: `{:?}` is what a tracing macro, a panic message and
        // an `unwrap` on a struct containing one will all reach for.
        let s = Secret::new(b"hunter2-correct-horse".to_vec());
        assert_eq!(format!("{s:?}"), "[redacted]");
        assert_eq!(format!("{s}"), "[redacted]");
        assert!(!format!("{s:?}").contains("hunter2"));

        // And nested inside another type, which is how it will actually appear.
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Account {
            email: String,
            password: Secret,
        }
        let a = Account {
            email: "me@example.com".into(),
            password: Secret::new(b"hunter2".to_vec()),
        };
        let printed = format!("{a:?}");
        assert!(printed.contains("me@example.com"), "{printed}");
        assert!(
            !printed.contains("hunter2"),
            "a derived Debug leaked the secret: {printed}"
        );
    }

    #[test]
    fn a_secret_from_a_string_consumes_the_original_allocation() {
        // `String::into_bytes` reuses the buffer, so the wiped allocation is the
        // one the caller had — not a zeroed copy sitting next to a live plaintext
        // one. This asserts the bytes survive the move; the wiping itself is
        // zeroize's guarantee and cannot be observed without `unsafe`.
        let s: Secret = String::from("correct horse").into();
        assert_eq!(s.expose(), b"correct horse");
        assert_eq!(s.len(), 13);
        assert!(!s.is_empty());
    }

    /// 10 §2.2 claims a secret "cannot be serialised into an IPC payload, a log
    /// line, or a prompt, because there is no code that can do it".
    ///
    /// That is a claim about something NOT existing, which no runtime assertion
    /// can make — a test can only exercise code that compiles. The guarantee is
    /// held by the absence of a `Serialize` impl plus 02 §5's typed boundary,
    /// where every command return type must be `Serialize`, so a secret in one
    /// is a compile error at the boundary.
    ///
    /// Recorded here rather than defended with a test that would pass whether or
    /// not the impl existed. If you are about to add `#[derive(Serialize)]` to
    /// `Secret`, this comment is the reason not to.
    #[test]
    fn the_absence_of_serialize_is_documented_not_tested() {}

    // --- §2.1, the capability probe ----------------------------------------

    #[test]
    fn a_probe_result_always_names_a_backend() {
        // 10 §2.1: "Never a fallback: plaintext on disk." Every outcome,
        // including the ones that mean "we could not tell", has to land on one
        // of the two real backends.
        for k in [
            Keyring::Available,
            Keyring::Activatable,
            Keyring::Absent,
            Keyring::NoSessionBus,
            Keyring::Unknown("whatever".into()),
        ] {
            let b = k.backend();
            assert!(
                b == Backend::SecretService || b == Backend::EncryptedVault,
                "{k:?} produced no usable backend"
            );
            // And the two "yes" states are the only ones that reach the keyring.
            assert_eq!(
                b == Backend::SecretService,
                matches!(k, Keyring::Available | Keyring::Activatable),
                "{k:?} disagreed with is_available()"
            );
        }
    }

    #[test]
    fn every_outcome_has_a_distinct_stable_token() {
        // The self-test verdict and the matrix parse these, so a collision would
        // make two different states indistinguishable in the evidence.
        let all = [
            Keyring::Available,
            Keyring::Activatable,
            Keyring::Absent,
            Keyring::NoSessionBus,
            Keyring::Unknown(String::new()),
        ];
        let mut seen = std::collections::HashSet::new();
        for k in &all {
            assert!(seen.insert(k.as_str()), "duplicate token for {k:?}");
        }
        assert_eq!(seen.len(), 5);
    }

    #[test]
    fn the_probe_answers_rather_than_hanging() {
        // 11 §2.1 requires launching to work with no Secret Service. Whatever
        // this machine has, the probe must RETURN — the failure this guards is
        // a startup that blocks on a bus that never answers.
        let t0 = std::time::Instant::now();
        let k = probe_keyring();
        assert!(
            t0.elapsed() < PROBE_TIMEOUT + Duration::from_secs(2),
            "the probe overran its own timeout: {:?}",
            t0.elapsed()
        );
        // Any variant is a pass here; which one depends on the machine. What is
        // asserted is that it produced one and named a backend.
        assert!(!k.as_str().is_empty());
    }

    #[test]
    fn an_impossibly_short_deadline_reports_unknown_not_absent() {
        // "We could not tell" must not be reported as "we checked and there is
        // none" — they lead to different bug reports, and conflating them is how
        // a broken probe looks like a machine without a keyring.
        let k = probe_keyring_with_timeout(Duration::from_nanos(1));
        assert!(
            matches!(k, Keyring::Unknown(_)),
            "a timed-out probe reported {k:?}"
        );
        assert_eq!(k.backend(), Backend::EncryptedVault);
    }
}
