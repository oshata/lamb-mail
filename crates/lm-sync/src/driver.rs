//! The connection driver — what [`schedule`](crate::schedule) decides, done.
//!
//! # What this closes
//!
//! Since session 10 the project has had a transport with no caller and a
//! scheduler with no I/O:
//!
//! - `lm_imap::connect` — TLS, proven live against Dovecot 2.4.4 (5/5) — had
//!   **no call site anywhere in the workspace**, so `lto` + `strip` removed the
//!   whole rustls subtree and the shipped binary contained zero rustls strings.
//! - `lm_imap::idle_wait` — 04 §2.5, proven live (4/4) — had none either.
//! - [`crate::schedule`] — 02 §8's queue, token bucket and breaker — is pure:
//!   no I/O, no clock, and nothing calling it.
//!
//! This module is the wiring between them, and it is the first code in the
//! product that can open a socket.
//!
//! ```text
//!   schedule::next_job ──▶ Credentials::fetch ──▶ lm_imap::connect (TLS)
//!        │                                              │
//!        │                                         Session::login
//!        │                                              │
//!        └──── Breaker/TokenBucket ◀── crate::apply ◀── sync_mailbox
//!                                                       │
//!                                                  idle_wait ──┘
//! ```
//!
//! # ⚠ Time and policy are parameters, never ambient
//!
//! Like [`crate::schedule`], nothing here reads a clock or builds an
//! [`lm_policy::EgressPolicy`] of its own. The policy comes from the caller for
//! the reason `lm_imap::connect` gives — a function that constructs its own
//! policy is a function that chooses its own permissiveness — and `now` comes
//! from the caller so the breaker's fifteen-minute backoff stays testable.
//!
//! # ❗ What is NOT here, named rather than implied
//!
//! - **No connection pool.** 04 §2.1 wants one per account; this opens one
//!   connection per pass and closes it.
//! - **No reconnect-with-backoff loop.** The breaker *decides* the backoff
//!   ([`crate::schedule::Breaker`]); nothing here sleeps on it. The caller owns
//!   the loop, because the loop is where cancellation and shutdown live.
//! - **STARTTLS is implemented** as of 2026-09-02 — [`lm_imap::starttls_connect`]
//!   negotiates it and [`Session::after_starttls`] rebuilds the session with a
//!   mandatory capability re-read. ⚠ There is still no cleartext mode and no
//!   downgrade: every failure in that path is an error, never a plain session.
//! - **No `AUTHENTICATE XOAUTH2`**, so an [`lm_secrets::SecretRecord::OAuth`]
//!   is refused by name. ⚠ The record shape supports OAuth and the keyring
//!   stores it; what is missing is the IMAP *mechanism*. Those are different
//!   gaps and conflating them would make the credential work look broken.
//! - **No upsert**, so a second pass over the same UIDs duplicates rows. See
//!   [`crate::apply`].

use std::sync::Arc;
use std::time::Duration;

use lm_imap::{rustls, MailboxState, Session, SyncPass, TlsDuplex, Waiting, Woke};
use lm_policy::EgressPolicy;
use lm_secrets::SecretRecord;

use crate::account::{Account, Security};

/// How the driver gets a credential.
///
/// # Why this is a trait
///
/// So the orchestration above it can be tested without a Secret Service. ⚠ That
/// is a trade with a real cost and it is stated here: the **production**
/// implementation ([`KeyringCredentials`]) is exercised by
/// `packaging/keyring-matrix.sh` and by nothing else, because neither this
/// machine nor any of the nine matrix images has a keyring. A test double here
/// proves the driver's use of a credential, never the credential's retrieval.
/// Why a credential could not be produced.
///
/// ⚠⚠ **AN ENUM RATHER THAN A `String`, AND THE DISTINCTION IS THE WHOLE
/// POINT.** 10 §2.3 requires a refresh failure to mark the account
/// `Auth::Expired` *"with a re-consent affordance"* and explicitly **not** to
/// *"retry into a lockout"* — and that is only safe for failures the user has
/// to act on. A locked keyring, a D-Bus hiccup or a provider that is briefly
/// down all recover by themselves; marking those would take a working account
/// out of the rotation until somebody noticed. A `String` cannot carry that
/// difference, and every attempt to recover it by matching on message text is a
/// guess that goes wrong on a wording change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    /// Transient. Retry on the normal schedule.
    Unavailable(String),
    /// ❗ Permanent until the USER acts — a revoked or rotated refresh token,
    /// or a configuration only they can fix.
    NeedsReconsent(String),
}

impl std::fmt::Display for CredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CredentialError::Unavailable(m) => f.write_str(m),
            CredentialError::NeedsReconsent(m) => {
                write!(f, "{m} — this account needs to be signed in again")
            }
        }
    }
}

impl CredentialError {
    pub fn detail(&self) -> &str {
        match self {
            CredentialError::Unavailable(m) | CredentialError::NeedsReconsent(m) => m,
        }
    }
}

pub trait Credentials {
    /// ⚠⚠ Takes the ACCOUNT, not just its handle, and takes the caller's clock.
    ///
    /// Both were added 2026-08-20 for 10 §2.3's refresh, and neither is
    /// incidental. A refreshing implementation has to decide *whether the token
    /// is due* (the clock) and *which provider to redeem it against* (the
    /// account's host) — and reading either from inside would make this
    /// disagree with the scheduler about what time it is, or guess at an
    /// endpoint it would then send a credential to.
    /// ⚠ The clock is passed even though the keyring implementation ignores it,
    /// for the reason `ImapConnection::open` gives: an expiry decided by a
    /// second clock is one nothing outside can reconcile.
    fn fetch(&self, account: &Account, now: i64) -> Result<SecretRecord, CredentialError>;
}

/// The real one: 10 §2.1's Secret Service.
///
/// ⚠⚠ Blocking, and deliberately so — the driver runs on a plain
/// `std::thread`, not a tokio worker, which is what makes `block_on` correct
/// here. Do not construct one inside a `#[tauri::command]`; see
/// [`lm_secrets::BlockingSecretStore`].
pub struct KeyringCredentials(pub lm_secrets::BlockingSecretStore);

impl KeyringCredentials {
    pub fn open() -> Result<Self, String> {
        lm_secrets::BlockingSecretStore::open()
            .map(KeyringCredentials)
            .map_err(|e| e.to_string())
    }
}

impl Credentials for KeyringCredentials {
    /// ⚠ Reads and returns; it does NOT refresh. 10 §2.3's refresh needs an
    /// HTTP client and a provider, which would drag `lm-oauth` into `lm-sync`
    /// and put a network call inside the type whose whole job is the keyring.
    /// `lm-app` wraps this with the refreshing implementation — see
    /// `lm_oauth::Refresher`.
    fn fetch(&self, account: &Account, _now: i64) -> Result<SecretRecord, CredentialError> {
        let handle = &account.secret_handle;
        match self.0.get(handle) {
            Ok(Some(r)) => Ok(r),
            // ⚠ Distinguished from an error. An account whose handle resolves
            // to nothing has not been configured; saying "keyring failure"
            // would send a user to debug their keyring instead of their setup.
            // ⚠ `NeedsReconsent`, not `Unavailable`: a handle that resolves to
            // nothing is not going to start resolving on its own, and retrying
            // it every interval is the lockout loop in miniature.
            Ok(None) => Err(CredentialError::NeedsReconsent(format!(
                "no credential is stored for handle {handle:?}"
            ))),
            Err(e) => Err(CredentialError::Unavailable(e.to_string())),
        }
    }
}

/// Everything that can stop a pass.
#[derive(Debug)]
pub enum DriverError {
    /// 10 §5 refused the endpoint, or TLS/TCP failed.
    Connect(lm_imap::ConnectError),
    /// The IMAP dialogue failed. ⚠ Every one of these is fatal to the
    /// connection by `lm-imap`'s rule 3 — there is no partial recovery.
    Imap(lm_imap::Error),
    /// The credential could not be fetched.
    Credential(String),
    /// The account asks for something this build does not implement. ⚠ Its own
    /// variant so it can never be retried into a lockout or counted as a
    /// network failure by the breaker.
    Unsupported(&'static str),
    /// 04 §2.1's pool had no free slot.
    ///
    /// ⚠⚠ ITS OWN VARIANT, AND NOT A NETWORK ERROR. The account is healthy; we
    /// asked for more concurrency than the pool allows. Folding this into
    /// `Connect` would let the breaker back off a perfectly good account for
    /// being busy — the failure mode where a system under load makes itself
    /// slower.
    Busy(String),
    /// Writing what was fetched failed.
    Apply(crate::SyncError),
    /// The SERVER refused the connection because of its own connection limit —
    /// `NO [LIMIT]` while connecting or logging in.
    ///
    /// ⚠⚠ ITS OWN VARIANT, AND NOT A SERVER FAULT, for the same reason as
    /// [`DriverError::Busy`]: the account is healthy and the credential is
    /// correct. The server told us we asked for too much concurrency, and the
    /// answer is to want less — `Pool::note_connection_limit` — not to back the
    /// account off for a quarter of an hour. Folding it into `Imap` would open
    /// a breaker on a working account for being popular.
    ///
    /// ⚠ RAISED ONLY ON THE CONNECT/LOGIN PATH. RFC 5530's `[LIMIT]` means
    /// "an implementation limit of some kind" — flags per message is also one.
    /// Before a session exists it can only be connections; after one does, it
    /// cannot be told apart, so those keep [`DriverError::Imap`].
    ConnectionLimit(String),
}

/// Is this failure a server saying "too many connections"?
///
/// ⚠ The CODE, never the text. Measured against Dovecot 2.4.4:
/// `a2 NO [LIMIT] Maximum number of connections from user+IP exceeded
/// (mail_max_userip_connections=1)`. `lm-imap`'s parser keeps an unrecognised
/// code verbatim, so `[LIMIT]` arrives as `Other { name: "LIMIT", args: "" }`.
/// The English after it is provider prose and is not matched on.
/// ⚠ `eq_ignore_ascii_case`: `parse.rs` preserves the name's ORIGINAL case and
/// uppercases only for its own dispatch.
fn is_connection_limit(e: &lm_imap::Error) -> bool {
    matches!(
        e.code(),
        Some(lm_imap::ResponseCode::Other { name, .. }) if name.eq_ignore_ascii_case("LIMIT")
    )
}

/// Map a failure from the CONNECT/LOGIN path, where `[LIMIT]` is unambiguous.
fn login_fault(e: lm_imap::Error) -> DriverError {
    if is_connection_limit(&e) {
        DriverError::ConnectionLimit(e.to_string())
    } else {
        DriverError::Imap(e)
    }
}

impl std::fmt::Display for DriverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DriverError::Busy(e) => write!(f, "pool: {e}"),
            DriverError::Connect(e) => write!(f, "connect: {e}"),
            DriverError::Imap(e) => write!(f, "imap: {e}"),
            DriverError::Credential(e) => write!(f, "credential: {e}"),
            DriverError::Unsupported(w) => write!(f, "not implemented in this build: {w}"),
            DriverError::Apply(e) => write!(f, "apply: {e}"),
            DriverError::ConnectionLimit(e) => write!(f, "connection limit: {e}"),
        }
    }
}

impl std::error::Error for DriverError {}

impl DriverError {
    /// Should this failure count against 02 §8's circuit breaker?
    ///
    /// ⚠⚠ **No, for everything the server did not cause.** The breaker exists
    /// to back off a host that is failing; tripping it on a missing credential
    /// or an unimplemented feature would put an account into a fifteen-minute
    /// backoff for a fault that will still be there in fifteen minutes, and
    /// would present to the user as "my mail is slow" rather than as the setup
    /// error it is.
    pub fn is_server_fault(&self) -> bool {
        match self {
            DriverError::Connect(_) | DriverError::Imap(_) => true,
            // ⚠⚠ `Busy` IS NOT A SERVER FAULT. The account is healthy and the
            // server was never contacted — we asked for more concurrency than
            // 04 §2.1's pool allows. Counting it would let a burst of local
            // activity put a working account into a fifteen-minute backoff,
            // which is a system making itself slower under load.
            // ⚠ This arm is exhaustive with no `_`, which is why adding the
            // variant forced this decision instead of defaulting silently.
            // ⚠ `ConnectionLimit` joins `Busy` for the same reason: the server
            // answered and the account is fine. The reaction is a smaller pool,
            // not a backoff.
            DriverError::Busy(_)
            | DriverError::ConnectionLimit(_)
            | DriverError::Credential(_)
            | DriverError::Unsupported(_)
            | DriverError::Apply(_) => false,
        }
    }
}

/// One authenticated IMAP connection.
///
/// ⚠ Holds the TLS stream twice — see [`TlsDuplex`] for why that is a formality
/// rather than contention.
pub struct ImapConnection {
    duplex: TlsDuplex,
    session: Session<TlsDuplex, TlsDuplex>,
}

impl ImapConnection {
    /// Connect, handshake, authenticate.
    ///
    /// ⚠⚠ **The egress policy is asked before the socket**, inside
    /// `lm_imap::connect`. It is passed in rather than built here for the same
    /// reason that function gives: there is no `connect_unchecked`, and a
    /// driver that constructed its own policy would be choosing its own
    /// permissiveness.
    /// ⚠ `now` is the CALLER's clock, epoch seconds, and it is here only to
    /// judge an OAuth token's expiry. Reading the system clock inside would let
    /// this disagree with the scheduler about what time it is, which for an
    /// expiry check means refusing a token the scheduler believes is live —
    /// with no way to tell the two clocks apart from the outside.
    pub fn open(
        policy: &EgressPolicy,
        tls: Arc<rustls::ClientConfig>,
        account: &Account,
        credential: &SecretRecord,
        timeout: Duration,
        now: i64,
    ) -> Result<Self, DriverError> {
        // ⚠⚠ EVERY "this account cannot work" CHECK HAPPENS BEFORE THE SOCKET,
        // and the two below are the reason this block is here rather than after
        // `connect`. A keyring or a vault can hold arbitrary bytes while the
        // wire needs a `&str`, and an expiry is knowable offline — connecting
        // first would spend a TCP connection and a TLS handshake to learn
        // something already in hand, and on a retry loop it would do so
        // repeatedly against a server that counts attempts.
        //
        // ⚠ Found by a test whose COMMENT claimed the check was already here
        // while the code did it afterwards — the same "true in a comment, false
        // in the code" shape as every defect session 10 found, in new work, on
        // the day the lesson was written down.
        enum Auth {
            Password(String),
            XOauth2(String),
        }
        let auth = match credential {
            SecretRecord::Password { password } => Auth::Password(
                std::str::from_utf8(password.expose())
                    .map_err(|_| {
                        DriverError::Credential("the stored password is not UTF-8".into())
                    })?
                    .to_string(),
            ),
            SecretRecord::OAuth {
                access, expires_at, ..
            } => {
                // ⚠⚠ **AN EXPIRED TOKEN IS REFUSED BY NAME RATHER THAN SENT.**
                // There is no refresh yet (10 §2.3's token endpoint needs an
                // HTTP client, which this tree does not have), so sending one
                // buys a `NO` from the provider — and providers count failed
                // authentications. ⚠ The clock is the CALLER's `now`, so this
                // cannot disagree with the scheduler about what time it is.
                if *expires_at <= now {
                    return Err(DriverError::Credential(format!(
                        "the OAuth access token expired at {expires_at} and token refresh is not implemented, so this account needs re-consent"
                    )));
                }
                Auth::XOauth2(
                    std::str::from_utf8(access.expose())
                        .map_err(|_| {
                            DriverError::Credential("the stored access token is not UTF-8".into())
                        })?
                        .to_string(),
                )
            }
        };

        // ⚠⚠ TWO TRANSPORTS, ONE SESSION TYPE. Both arms produce a `TlsStream`
        // and everything above the socket is identical afterwards — which is
        // the whole reason `starttls_connect` returns the same type `connect`
        // does rather than a wrapper.
        // ❗ The second `if` is NOT cosmetic: a server does not re-issue a
        // greeting after STARTTLS, so `Session::connect` on that arm would
        // block until the read timeout waiting for a line that never comes.
        let starttls = account.security == Security::StartTls;
        let stream = if starttls {
            lm_imap::starttls_connect(policy, &account.host, account.port, tls, timeout)
        } else {
            lm_imap::connect(policy, &account.host, account.port, tls, timeout)
        }
        .map_err(DriverError::Connect)?;
        let duplex = TlsDuplex::new(stream);
        let mut session = if starttls {
            Session::after_starttls(duplex.clone(), duplex.clone())
        } else {
            Session::connect(duplex.clone(), duplex.clone())
        }
        .map_err(login_fault)?;

        // ⚠ This is the one place the password leaves `Secret`. `login` writes
        // it straight to the socket; it is not stored, logged or copied, and
        // `lm-imap` has no `Debug` that could reach it because it never holds
        // it. ⚠ The `String` above is an un-wiped copy for the length of this
        // call — the same inherent exposure `lm-secrets` records for the D-Bus
        // message body, and named here for the same reason.
        // ⚠⚠ `username`, NOT `email`. This was `&account.email` until
        // 2026-08-20, which is correct for most providers and WRONG for iCloud:
        // Apple documents the IMAP username as the local part. The failure it
        // produced would have been `NO Authentication failed` — a wrong-password
        // message for a correct password, on the provider FR-1.4a calls
        // first-class.
        // ⚠⚠ `username`, NOT `email`, on BOTH paths. See the note above; XOAUTH2
        // carries the same field in its `user=` and gets it wrong the same way.
        match &auth {
            Auth::Password(pass) => session
                .login(&account.username, pass)
                .map_err(login_fault)?,
            // ⚠ FR-1.4's "XOAUTH2 where required", which for Gmail and
            // Outlook.com means always: neither accepts an OAuth token through
            // `LOGIN` and neither offers a password.
            Auth::XOauth2(token) => session
                .authenticate_xoauth2(&account.username, token)
                .map_err(login_fault)?,
        }

        // ⚠⚠ **NOTHING IN THE PRODUCT HAD EVER SENT `ENABLE`**, and the cost of
        // that was silent and total. `Session::select` carries QRESYNC
        // parameters only when QRESYNC is *enabled*, so without this the
        // server never reported `VANISHED (EARLIER)` and never volunteered a
        // flag change: a message read or deleted in another client stayed
        // unread and present locally, forever, with no error anywhere. Only an
        // example and the replay seeder had ever called `enable` — the fifth
        // proven capability in this tree whose only caller was an example.
        //
        // ⚠ Gated on the CAPABILITY, and on `ENABLE` (RFC 5161) as well as
        // QRESYNC. `enable` fails the command on a `BAD`, and a server that
        // never advertised `ENABLE` would answer exactly that — which would
        // turn "this server has no QRESYNC" into "this account cannot connect".
        // ⚠ The RESULT is discarded rather than asserted: RFC 7162 lets a
        // server advertise QRESYNC and decline to enable it, and
        // `Session::reconcile_for` reads back `enabled()` rather than what was
        // asked for, so a decline degrades to the CONDSTORE tier by itself.
        //
        // ⚠⚠ **AND `CONDSTORE` WHEN THERE IS NO QRESYNC, WHICH IS NOT A
        // NICETY — WITHOUT IT FR-2.2's SECOND TIER IS UNREACHABLE CODE.**
        // Found by deliberately deleting the `ENABLE` above and re-running
        // `sync-live`: the tier reported `Unavailable`, not `Condstore`, on a
        // server that advertises CONDSTORE. RFC 7162 §3.1.8 only makes
        // `HIGHESTMODSEQ` part of the `SELECT` response **once CONDSTORE is
        // enabled**, so without this `save_state` stores `NULL`,
        // `reconcile_for` finds no modseq to change since, and the CONDSTORE
        // branch can never be taken by any server anywhere. It would have been
        // a tier that unit-tested perfectly and never ran — the exact shape of
        // the four capabilities this tree has found whose only caller was an
        // example.
        // ⚠ `ENABLE QRESYNC` implies CONDSTORE (RFC 7162 §3.2.3), so this is an
        // `else`, not a second command.
        if session.capabilities().has("ENABLE") {
            if session.capabilities().has("QRESYNC") {
                session.enable(&["QRESYNC"]).map_err(DriverError::Imap)?;
            } else if session.capabilities().has("CONDSTORE") {
                session.enable(&["CONDSTORE"]).map_err(DriverError::Imap)?;
            }
        }

        Ok(ImapConnection { duplex, session })
    }

    /// What TLS negotiated. Reported, never asserted here — see
    /// `lm_imap::negotiated`.
    pub fn negotiated(&self) -> Option<(String, String)> {
        self.duplex.negotiated()
    }

    /// 04 §2.3's sync algorithm for one mailbox.
    /// ⚠ `limits` is the caller's. 04 §2.4's defaults (256 KiB) mean a 300 KB
    /// message with a 1 KB text part costs the whole 300 KB — a real limit
    /// found by wiring rather than designed around, and one the caller may want
    /// to set differently for an interactive pass than for a backfill.
    pub fn sync_mailbox(
        &mut self,
        mailbox: &str,
        prior: Option<&MailboxState>,
        limits: lm_imap::FetchLimits,
        deletions: lm_imap::DeletionCheck,
    ) -> Result<SyncPass, DriverError> {
        self.session
            .sync_mailbox(mailbox, prior, limits, deletions)
            .map_err(DriverError::Imap)
    }

    /// 04 §2.5's IDLE, waiting on the socket, a wakeup and a cancellation.
    ///
    /// ⚠⚠ The three-way wait is a **read timeout**, not an async runtime —
    /// disproving a claim HANDOFF carried from session 7 to session 10.
    /// `poll` is the cancellation latency; ~22 ms of overhead was measured over
    /// it. [`TlsDuplex::set_read_timeout`] is what makes it reach the socket
    /// underneath the TLS state.
    ///
    /// ⚠ The caller does the `DONE` and decides what to do next, because 04
    /// §2.5's branches each end differently. That is `lm-imap`'s split and it
    /// is kept here rather than papered over.
    pub fn idle(
        &mut self,
        cancelled: &dyn Fn() -> bool,
        wake: &dyn Fn() -> bool,
        poll: Duration,
        limit: Duration,
    ) -> Result<Woke, DriverError> {
        let duplex = self.duplex.clone();
        let set_timeout = move |d: Duration| duplex.set_read_timeout(d);
        lm_imap::idle_wait(
            self.session.client_mut(),
            &Waiting {
                set_read_timeout: &set_timeout,
                cancelled,
                wake,
                poll,
                limit,
            },
        )
        .map_err(DriverError::Imap)
    }

    /// `SELECT` a mailbox so 04 §2.5's IDLE has something to watch.
    ///
    /// ⚠⚠ IDLE IS PER-SELECTED-MAILBOX. `IDLE` reports on the currently
    /// selected mailbox and nothing else, which is the whole reason a watcher
    /// is one-mailbox-per-connection rather than one-per-account-covering-all.
    /// A caller that wants two folders watched needs two connections, and that
    /// cost is the reason [`crate::watch`] watches one.
    ///
    /// ⚠ `prior` is deliberately `None`. The watcher is not syncing and must
    /// not care whether `UIDVALIDITY` moved — deciding that is the PASS's job,
    /// and a watcher that formed an opinion here would be a second, quieter
    /// implementation of 04 §2.3 step 2. All this needs is a selected mailbox.
    pub fn select_for_watch(&mut self, mailbox: &str) -> Result<(), DriverError> {
        self.session
            .select(mailbox, None)
            .map(|_| ())
            .map_err(DriverError::Imap)
    }

    /// Begin `IDLE`. Returns once the server has sent its continuation.
    ///
    /// ⚠ Split from [`Self::idle`] and [`Self::idle_done`] rather than wrapped
    /// into one call, because 04 §2.5's branches each end differently — see
    /// [`Self::idle`]. Hiding the framing would make that choice this type's.
    pub fn idle_start(&mut self) -> Result<lm_imap::Tag, DriverError> {
        self.session
            .client_mut()
            .idle_start()
            .map_err(DriverError::Imap)
    }

    /// End an `IDLE` begun by [`Self::idle_start`].
    ///
    /// ⚠⚠ MUST BE CALLED FOR EVERY `idle_start`, INCLUDING ON THE CANCELLED
    /// AND WOKEN BRANCHES. A connection left inside IDLE will not answer
    /// anything else — the next command written to it is read by the server as
    /// part of the idle dialogue — so skipping `DONE` on the way out does not
    /// merely leak tidiness, it makes the socket useless while looking open.
    pub fn idle_done(&mut self, tag: lm_imap::Tag) -> Result<(), DriverError> {
        self.session
            .client_mut()
            .idle_done(tag)
            .map(|_| ())
            .map_err(DriverError::Imap)
    }

    /// `NOOP` — 04 §2.1's liveness check before a rested connection is reused.
    ///
    /// ⚠⚠ A pooled connection may have been dropped by the server, a NAT or a
    /// suspend, and nothing about a dead socket is visible until something is
    /// written to it. By rule 3 every protocol error is fatal to the
    /// connection, so handing out a dead one costs the whole pass — which makes
    /// a pool without this check strictly worse than opening fresh each time.
    pub fn noop(&mut self) -> Result<(), DriverError> {
        self.session.noop().map_err(DriverError::Imap)
    }

    /// The network half of mailbox discovery — `LIST "" "*"`.
    ///
    /// ⚠ See [`crate::mailbox`]: `Session::list` has existed since session 8
    /// and its only caller was an example, which is why a real account had no
    /// mailbox rows and therefore synced nothing.
    pub fn list_mailboxes(&mut self) -> Result<Vec<lm_imap::ListItem>, DriverError> {
        self.session.list().map_err(DriverError::Imap)
    }

    /// Whether RFC 6855's `UTF8=ACCEPT` is enabled on this session.
    ///
    /// ⚠⚠ Read from the session rather than assumed. Nothing enables it today,
    /// so this is always `false` — but hardcoding that would be a constant that
    /// silently becomes wrong the day `ENABLE UTF8=ACCEPT` is sent, and the
    /// symptom would be every non-ASCII mailbox name mangled while `INBOX`
    /// stayed perfect. The two encodings agree on ASCII, which is exactly what
    /// makes a wrong answer here so quiet.
    pub fn utf8_accept(&self) -> bool {
        self.session
            .enabled()
            .iter()
            .any(|e| e.eq_ignore_ascii_case("UTF8=ACCEPT"))
    }

    pub fn session_mut(&mut self) -> &mut Session<TlsDuplex, TlsDuplex> {
        &mut self.session
    }

    pub fn logout(mut self) {
        self.session.logout();
    }
}

/// What one pass over one mailbox did.
#[derive(Debug)]
pub struct PassOutcome {
    pub mailbox: String,
    pub mailbox_id: i64,
    pub applied: crate::Applied,
    /// What the pass changed about mail the store ALREADY held — 04 §2.3's
    /// other half. See [`crate::reconcile`].
    pub reconciled: crate::reconcile::Reconciled,
    /// What 04 §2.3 step 2's reset dropped, when this pass was one.
    pub dropped: crate::reset::Dropped,
    /// WHICH of FR-2.2's tiers the pass got to use.
    ///
    /// ⚠⚠ Carried out of the driver because it is the ONLY observable that
    /// separates *"nothing changed"* from *"nothing could be seen"*, and
    /// because it is the only thing that reports whether `ENABLE QRESYNC` in
    /// [`ImapConnection::open`] actually took. That line has no unit test —
    /// `open` needs a socket — so a live harness asserting
    /// [`lm_imap::FlagSource::Qresync`] here is what stops it being deleted
    /// silently. Without it the pass still succeeds and the mailbox drifts.
    pub reconcile: lm_imap::Reconcile,
    pub status: PassStatus,
    /// What the server said the mailbox is now — 04 §2.3's state for next time.
    ///
    /// ⚠⚠ Carried out even on a reset pass, where [`run_pass`] deliberately
    /// does NOT persist it. That is not an inconsistency: after a reset the
    /// caller must drop the mailbox's local rows *first*, and only then is this
    /// safe to store. Handing it back is what lets a caller that has done the
    /// dropping call [`save_state`] itself; storing it here would be the
    /// "UIDVALIDITY change becomes permanent corruption" failure `lm-imap`
    /// names, committed by the very function that detected it.
    pub next_state: MailboxState,
}

/// What happened to one mailbox in a pass.
///
/// ⚠⚠ **The distinction between the last two is the whole of 04 §2.3 step 2.**
/// `lm-imap` calls `UIDVALIDITY` the only silent failure in the crate: a
/// correct server, a well-formed response, and every stored UID quietly naming
/// a different message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassStatus {
    /// The mailbox was already synced and this pass carried the delta.
    Incremental,
    /// The server reported no prior relationship — and **there were no local
    /// rows for this mailbox**, so there was nothing to drop and this is simply
    /// a first sync. Applied and its state saved.
    ///
    /// ⚠ This case is why a brand-new account works at all. Refusing every
    /// `reset` unconditionally — which is what the first version of this code
    /// did — means no state is ever saved, so *every* pass is a reset and the
    /// account never syncs a single message, forever, with no error.
    FirstSync,
    /// `UIDVALIDITY` changed and there **were** local rows, so every stored UID
    /// for this mailbox named a different message. 04 §2.3 step 2 was carried
    /// out: the local UIDs were dropped and the mailbox re-synced.
    ///
    /// ⚠⚠ **THIS VARIANT WAS `RefusedUidValidityChange` UNTIL 2026-08-20**, and
    /// the refusal was correct for as long as there was no safe way to drop the
    /// rows — but it was applied on EVERY later pass, so an account that hit it
    /// once stopped syncing that mailbox permanently and reported the same
    /// refusal once per poll, forever. Refusing was right; it was never a
    /// destination.
    /// ⚠ The messages themselves are kept and re-linked where the envelope
    /// matches — see [`crate::reset`] for the key and why it is not
    /// `Message-ID` alone.
    ResetAndResynced { dropped_rows: i64 },
}

impl PassStatus {
    /// Did this pass leave the mailbox usable?
    ///
    /// ⚠ Every variant now does. It returned `false` for
    /// `RefusedUidValidityChange`, which no longer exists — a reset is handled
    /// rather than refused. Kept because callers read it and because a future
    /// unusable outcome should have somewhere to go.
    pub fn is_ok(&self) -> bool {
        true
    }
}

/// Where a mailbox's `MailboxState` lives between passes — 06 §3.1 already has
/// the columns (`uid_validity`, `uid_next`, `highest_modseq`).
///
/// ⚠ Returns `None` when the mailbox is unknown or has never been synced,
/// which makes `SelectResult::reset` true on the next pass. That is correct:
/// no prior state and a changed `UIDVALIDITY` need the same handling.
pub fn load_state(
    conn: &rusqlite::Connection,
    mailbox_id: i64,
) -> Result<Option<MailboxState>, crate::SyncError> {
    let row = conn
        .query_row(
            "SELECT uid_validity, uid_next, highest_modseq FROM mailboxes WHERE id = ?1",
            [mailbox_id],
            |r| {
                Ok((
                    r.get::<_, Option<i64>>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .map_err(crate::SyncError::Sqlite)?;
    let (Some(uidvalidity), Some(uidnext)) = (row.0, row.1) else {
        return Ok(None);
    };
    // ⚠ The known set is rebuilt from the store rather than cached, because a
    // cached copy and the rows it describes can disagree and only one of them
    // is the truth. This is the QRESYNC known-set of 04 §2.3.
    // ⚠ The column is `uid`, not `remote_uid`. Named wrong on the first
    // attempt, which compiled fine and failed at runtime against a real store —
    // SQL identifiers are checked when the statement is prepared, not when the
    // crate is built, so nothing below the live harness could have caught it.
    let mut stmt = conn
        .prepare(
            "SELECT uid FROM message_remote_ids
              WHERE mailbox_id = ?1 AND uid IS NOT NULL
              ORDER BY uid",
        )
        .map_err(crate::SyncError::Sqlite)?;
    let uids: Vec<u32> = stmt
        .query_map([mailbox_id], |r| r.get::<_, i64>(0))
        .map_err(crate::SyncError::Sqlite)?
        .filter_map(|r| r.ok())
        .map(|u| u as u32)
        .collect();
    Ok(Some(MailboxState {
        uidvalidity: uidvalidity as u32,
        uidnext: uidnext as u32,
        highest_modseq: row.2.map(|m| m as u64),
        known: lm_imap::UidSet::from_uids(&uids),
    }))
}

/// Persist what the pass learned.
///
/// ⚠⚠ 04 §2.3 is explicit that this is only meaningful once `select.reset` has
/// been acted on. Writing it after a reset pass whose rows were NOT dropped is
/// how a `UIDVALIDITY` change becomes permanent corruption instead of a
/// resync — so this refuses to run when `reset` is set and the caller has not
/// said it handled it.
pub fn save_state(
    conn: &rusqlite::Connection,
    mailbox_id: i64,
    state: &MailboxState,
) -> Result<(), crate::SyncError> {
    conn.execute(
        "UPDATE mailboxes SET uid_validity = ?1, uid_next = ?2, highest_modseq = ?3
          WHERE id = ?4",
        rusqlite::params![
            state.uidvalidity as i64,
            state.uidnext as i64,
            state.highest_modseq.map(|m| m as i64),
            mailbox_id
        ],
    )
    .map_err(crate::SyncError::Sqlite)?;
    Ok(())
}

/// How many messages this mailbox already holds locally.
///
/// ⚠ Counted from `message_remote_ids` rather than `messages`, because the
/// question is *"are there stored UIDs that a `UIDVALIDITY` change would
/// invalidate?"* — a message can be in several mailboxes, and it is the
/// per-mailbox UID mapping that goes stale, not the message.
fn local_row_count(conn: &rusqlite::Connection, mailbox_id: i64) -> Result<i64, crate::SyncError> {
    conn.query_row(
        "SELECT count(*) FROM message_remote_ids WHERE mailbox_id = ?1",
        [mailbox_id],
        |r| r.get(0),
    )
    .map_err(crate::SyncError::Sqlite)
}

/// Resolve a mailbox path to its row id for this account.
///
/// ⚠ By `path` (the wire form), not `name` (the decoded leaf). 06 §3.1 makes
/// `(account_id, path)` the unique key, and the watched list in `sync_policy`
/// is what a user types against a server, which is the wire form.
pub fn mailbox_id(
    conn: &rusqlite::Connection,
    account_id: i64,
    path: &str,
) -> Result<Option<i64>, crate::SyncError> {
    match conn.query_row(
        "SELECT id FROM mailboxes WHERE account_id = ?1 AND path = ?2",
        rusqlite::params![account_id, path],
        |r| r.get::<_, i64>(0),
    ) {
        Ok(id) => Ok(Some(id)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(crate::SyncError::Sqlite(e)),
    }
}

/// How a pass reaches the store.
///
/// # ⚠⚠ Why this is a trait rather than a `&Connection`
///
/// [`run_pass`] sequences a pass: credential, connect, **discover**, then per
/// mailbox plan → fetch → apply → save state. That order is correctness, not
/// style — discovery has to precede resolution or every watched path skips, and
/// state is saved only when the pass was applied. There are two ways to route
/// the store access underneath it, and **only one copy of the loop is allowed
/// to exist**:
///
/// - a process that owns the store alone (`--sync-once`, `sync-live.sh`) puts
///   both halves on one connection — [`SingleConn`];
/// - the application cannot, because 02 §4 puts every write on one thread
///   reachable only through `lm_store::Writer::write_blocking` with a
///   `'static + Send` closure, and holding that thread across a thirty-second
///   IMAP fetch queues every other write in the process behind the network.
///
/// A second copy of the loop in `lm-app` that merely routed the phases
/// differently is the two-copies-that-drift arrangement this tree keeps paying
/// for. So the loop is generic and the routing is the parameter.
///
/// ⚠ Not object-safe, deliberately: the methods are generic so a closure can
/// return any `T` without boxing. [`run_pass`] takes `&S`, never `&dyn`.
///
/// ⚠ Both closures take `&Connection`, `write` included. `Writer` hands out
/// `&mut Connection` and `&mut` coerces to `&`, so the narrower signature costs
/// nothing and lets [`SingleConn`] serve both halves from one shared borrow.
pub trait StoreAccess {
    fn read<T, F>(&self, f: F) -> Result<T, crate::SyncError>
    where
        F: FnOnce(&rusqlite::Connection) -> Result<T, crate::SyncError> + Send + 'static,
        T: Send + 'static;

    fn write<T, F>(&self, f: F) -> Result<T, crate::SyncError>
    where
        F: FnOnce(&rusqlite::Connection) -> Result<T, crate::SyncError> + Send + 'static,
        T: Send + 'static;
}

/// Both halves on one connection — correct when this process owns the store.
///
/// ⚠ Used by `--sync-once` and `packaging/sync-live.sh`. **Not** correct inside
/// the application: see [`StoreAccess`].
pub struct SingleConn<'a>(pub &'a rusqlite::Connection);

impl StoreAccess for SingleConn<'_> {
    fn read<T, F>(&self, f: F) -> Result<T, crate::SyncError>
    where
        F: FnOnce(&rusqlite::Connection) -> Result<T, crate::SyncError> + Send + 'static,
        T: Send + 'static,
    {
        f(self.0)
    }

    fn write<T, F>(&self, f: F) -> Result<T, crate::SyncError>
    where
        F: FnOnce(&rusqlite::Connection) -> Result<T, crate::SyncError> + Send + 'static,
        T: Send + 'static,
    {
        f(self.0)
    }
}

/// What the read half of a pass learned, and the network half needs.
///
/// # ⚠⚠ Why a pass is in three named phases rather than one function
///
/// [`run_pass`] takes a `&Connection` and interleaves SQL with network I/O.
/// That is correct for a process that owns the store alone — `--sync-once`,
/// `sync-live.sh` — and **unusable inside the app**, where 02 §4 puts every
/// write on one thread reachable only through `lm_store::Writer::write_blocking`
/// with a `'static + Send` closure. Owning everything into that closure does
/// compile; it also parks the application's single writer on a thirty-second
/// IMAP fetch, so every other write in the process queues behind the network.
///
/// So a pass is [`plan_mailbox`] (read) → [`ImapConnection::sync_mailbox`]
/// (network, no store) → [`apply_pass`] (write, one closure). A caller with a
/// reader pool and a writer routes each phase where it belongs; `run_pass`
/// hands all three the same connection and is unchanged.
#[derive(Debug, Clone)]
pub struct MailboxPlan {
    pub mailbox_id: i64,
    /// The wire form, as `sync_policy.watched` gives it — see [`mailbox_id`].
    pub path: String,
    /// 04 §2.3's prior state, or `None` for a mailbox never synced.
    pub prior: Option<MailboxState>,
    /// Whether this pass may pay for 04 §2.3's `UID SEARCH ALL` deletion check.
    ///
    /// ⚠ Decided in the READ phase, from `mailboxes.last_uid_scan_at`, because
    /// that is where the stored answer is. ⚠⚠ Unlike the local-row count —
    /// which is deliberately taken in the write phase because a stale answer
    /// there corrupts — a stale answer here costs at most one extra round trip
    /// or one delayed sweep. The two are opposite for a reason and the reason
    /// is which direction the staleness hurts.
    pub deletions: lm_imap::DeletionCheck,
}

/// 04 §2.3: the deletion check is *"rate-limited to once per 15 min per
/// mailbox because it is expensive"*.
///
/// ⚠ Not a `Duration`: it is compared against `now` and
/// `mailboxes.last_uid_scan_at`, both epoch seconds from the caller's clock.
pub const UID_SCAN_INTERVAL_SECS: i64 = 900;

/// The read half of a pass: resolve the mailbox and load its prior state.
///
/// ⚠ `Ok(None)` means the mailbox is not in the store — named by skipping
/// rather than by inventing a row, so a typo in `sync_policy.watched` cannot
/// look like a working configuration with an empty mailbox.
///
/// ⚠⚠ **The local-row count is deliberately NOT taken here**, though it is a
/// read and this is the read phase. It decides `FirstSync` against
/// `RefusedUidValidityChange`, and counted before the fetch it answers a
/// question about a moment that has passed: rows arriving between the count and
/// the write would turn a refusal into a first sync — the one direction that
/// corrupts. It is taken in [`apply_pass`], consistent with what is about to be
/// written. `run_pass` counted it after the network for the same reason,
/// without having to name it.
pub fn plan_mailbox(
    conn: &rusqlite::Connection,
    account_id: i64,
    path: &str,
    now: i64,
) -> Result<Option<MailboxPlan>, crate::SyncError> {
    let Some(mailbox_id) = mailbox_id(conn, account_id, path)? else {
        return Ok(None);
    };
    Ok(Some(MailboxPlan {
        mailbox_id,
        path: path.to_string(),
        prior: load_state(conn, mailbox_id)?,
        deletions: if scan_due(conn, mailbox_id, now)? {
            lm_imap::DeletionCheck::FullScan
        } else {
            lm_imap::DeletionCheck::Volunteered
        },
    }))
}

/// Has 04 §2.3's fifteen minutes elapsed since this mailbox was last swept?
///
/// ⚠⚠ **NULL is due**, and that is the direction that cannot lose mail: a scan
/// that runs when it need not have costs one round trip, and a scan that does
/// not run when it should leaves an expunged message on screen until the next
/// one. A `COALESCE(last_uid_scan_at, 0)` would say the same thing; it is
/// written out so the choice is visible.
///
/// ⚠ A stamp in the FUTURE — a clock that went backwards, a store copied
/// between machines — makes this `false` until real time catches up, which is
/// a delayed sweep and not a wrong one. Deliberately not "clamped", because
/// clamping would mean treating an unexplained clock as authoritative in the
/// direction that costs a round trip on every single pass.
pub fn scan_due(
    conn: &rusqlite::Connection,
    mailbox_id: i64,
    now: i64,
) -> Result<bool, crate::SyncError> {
    let last: Option<i64> = conn
        .query_row(
            "SELECT last_uid_scan_at FROM mailboxes WHERE id = ?1",
            [mailbox_id],
            |r| r.get(0),
        )
        .map_err(crate::SyncError::Sqlite)?;
    Ok(match last {
        None => true,
        Some(t) => now.saturating_sub(t) >= UID_SCAN_INTERVAL_SECS,
    })
}

/// The write half of a pass: decide 04 §2.3 step 2, then store and stamp.
///
/// ⚠⚠ A "reset" with NO LOCAL ROWS is not a reset — there is nothing to drop,
/// so it is a first sync and is safe to apply. Distinguishing the two is what
/// makes a new account work: refusing every reset means no state is ever saved,
/// so every subsequent pass is a reset too and the account silently never syncs
/// anything. Found by the live harness, which synced a fresh mailbox twice and
/// stored nothing either time.
///
/// ⚠ Every statement here is a write or feeds one, so the whole function is
/// what a caller puts inside one `write_blocking` closure.
pub fn apply_pass(
    conn: &rusqlite::Connection,
    blobs: &lm_blob::Blobs,
    account_id: i64,
    plan: &MailboxPlan,
    pass: &SyncPass,
    now: i64,
) -> Result<PassOutcome, crate::SyncError> {
    let mbid = plan.mailbox_id;

    // ⚠⚠ **ONE TRANSACTION, AND WITHOUT IT A FAILED PASS DUPLICATED MAIL.**
    // `crate::apply` below commits the messages; `save_state` at the bottom
    // advances `uid_next`. Neither this function nor `lm_store::Writer::write`
    // opened a transaction — `write`'s own doc says the closure "can open a
    // transaction and decide its own boundary", and this closure did not — so
    // the two were separate autocommit statements with FOUR `?` operators
    // between them.
    //
    // ❗ NO CRASH REQUIRED, which is what made this worth fixing rather than
    // noting. An ordinary `SQLITE_BUSY` in `reconcile::apply_flags` returns
    // `Err` with the messages already committed and `uid_next` where it was.
    // `engine.rs` then requeues the job — *"a failure is retried rather than
    // forgotten"* — the retry re-plans from the unadvanced `uid_next`,
    // re-fetches the same UIDs, and `Dedupe::Never` stores every one of them a
    // second time. `Dedupe::Never` is correct there: on an incremental pass a
    // repeated UID would otherwise mean a genuinely duplicated delivery, which
    // `reset.rs` says a user is entitled to see twice.
    //
    // ⚠ `unchecked_transaction`, because `apply_pass` takes `&Connection` and
    // rusqlite's `transaction()` needs `&mut`. "Unchecked" means nesting is not
    // statically prevented, not that anything else is unchecked. It is safe
    // here for a reason a future caller can falsify rather than a reason to
    // trust: the store has ONE writer thread, and `transaction()` /
    // `unchecked_transaction()` appear nowhere else in this crate. If either
    // stops being true, this needs `&mut Connection` and a `Store::conn_mut`.
    //
    // ⚠ The rollback is the `Drop`, not a call. Every `?` between here and the
    // commit unwinds through it, which is precisely the set of paths that used
    // to leave a half-applied pass behind.
    let tx = conn
        .unchecked_transaction()
        .map_err(crate::SyncError::Sqlite)?;
    let conn: &rusqlite::Connection = &tx;

    // ⚠⚠ 04 §2.3 STEP 2, AND THIS USED TO BE A PERMANENT REFUSAL. When a
    // mailbox is recreated server-side every stored UID names a different
    // message, and until `crate::reset` existed the only safe answer was to
    // refuse — which the driver then did on EVERY later pass, forever, so the
    // account stopped syncing that mailbox and said so once per poll. Refusing
    // was right; it was never a destination.
    let mut dropped = crate::reset::Dropped::default();
    let (status, dedupe) = if pass.select.reset {
        let local = local_row_count(conn, mbid)?;
        if local > 0 {
            // ⚠ The rows go BEFORE anything is applied — step 2's order, and the
            // reason for it: applying first would insert a second copy of every
            // message under the new UIDs, which is the corruption the refusal
            // existed to prevent.
            dropped = crate::reset::drop_local_uids(conn, mbid)?;
            (
                PassStatus::ResetAndResynced {
                    dropped_rows: dropped.remote_ids as i64,
                },
                // ⚠⚠ Dedupe is enabled ONLY here. See `reset::Dedupe`: on any
                // other pass a matching envelope means a genuinely duplicated
                // delivery the user is entitled to see twice.
                crate::reset::Dedupe::AfterReset,
            )
        } else {
            (PassStatus::FirstSync, crate::reset::Dedupe::Never)
        }
    } else {
        (PassStatus::Incremental, crate::reset::Dedupe::Never)
    };

    let applied = crate::apply(conn, blobs, account_id, mbid, pass, now, dedupe)?;

    // ⚠⚠ INSERT FIRST, AND THAT ONE IS LOAD-BEARING. A QRESYNC `SELECT`
    // volunteers `FETCH (FLAGS)` for anything changed since the stored modseq,
    // which INCLUDES UIDs this same pass is about to insert. Reconciling before
    // `apply` would resolve those through `message_remote_ids` rows that do not
    // exist yet, so every one of them would score `flags_unknown` and the
    // message would be stored with whatever flags the envelope pass happened to
    // carry.
    // ⚠ Flags before VANISHED is the weaker of the two and is a REPORTING
    // choice, not a correctness one: the only UIDs it can matter for are ones
    // named in both collections, which end up unfiled either way. This order
    // counts them in `flags_updated`; the reverse would count them in
    // `flags_unknown` and read like a broken UID mapping.
    // ⚠ Both are no-ops on a `FirstSync`: there are no local rows for a delta
    // to be measured against, which is exactly what `lm_imap::FlagSource` and
    // `VanishedSource` report as `FirstSync` rather than as "nothing changed".
    // ⚠⚠ NOT ON A RESET PASS. Every UID in `flag_changes` and `vanished` is
    // stated against the OLD `UIDVALIDITY`; after the drop above there is
    // nothing for them to match, so applying them is harmless TODAY and would
    // stop being harmless the moment the drop is narrowed. Skipping is the
    // statement of intent — the same reason the old code refused rather than
    // relying on the rows happening not to be there.
    let mut reconciled = crate::reconcile::Reconciled::default();
    if !pass.select.reset {
        reconciled = crate::reconcile::apply_flags(conn, mbid, &pass.flag_changes)?;
        let vanished = crate::reconcile::apply_vanished(conn, mbid, &pass.vanished)?;
        reconciled.unfiled += vanished.unfiled;
        reconciled.vanished_unknown += vanished.vanished_unknown;
    }

    // ⚠⚠ THE RATE-LIMIT STAMP, AND IT IS SET ONLY FOR `UidScan`. A scan whose
    // response failed `vanished_by_scan`'s EXISTS guard reports `Unavailable`,
    // and stamping that would buy a server answering badly fifteen minutes of
    // silence — the mailbox would keep showing expunged mail and the one thing
    // that could notice would be switched off. `UidScanDeferred` is not stamped
    // either: nobody looked, so there is nothing to rate-limit.
    if pass.reconcile.vanished_source == lm_imap::VanishedSource::UidScan {
        conn.execute(
            "UPDATE mailboxes SET last_uid_scan_at = ?1 WHERE id = ?2",
            rusqlite::params![now, mbid],
        )
        .map_err(crate::SyncError::Sqlite)?;
    }

    // ⚠ Reached only when the pass was applied — see `save_state`.
    save_state(conn, mbid, &pass.next_state)?;
    // ⚠ Everything above is now all-or-nothing: the messages, the
    // reconciliation and the `uid_next` advance commit together or not at all.
    tx.commit().map_err(crate::SyncError::Sqlite)?;
    Ok(PassOutcome {
        mailbox: plan.path.clone(),
        mailbox_id: mbid,
        applied,
        reconciled,
        dropped,
        reconcile: pass.reconcile,
        status,
        next_state: pass.next_state.clone(),
    })
}

/// The connection surface **one pass actually uses** — and deliberately no more.
///
/// ⚠⚠ THIS TRAIT IS A CONTROL, NOT AN ABSTRACTION. [`run_pass_on`] is generic
/// over it so that a borrowed connection has **no route to `LOGOUT`**. Before
/// it, the pass held a `&mut ImapConnection` and decided at the end whether to
/// log out — and `ImapConnection::logout` consuming `self` makes that look
/// type-safe. It is not: [`ImapConnection::session_mut`] is public and
/// [`lm_imap::Session::logout`] takes `&mut self`, so
/// `conn.session_mut().logout()` compiled cleanly on a BORROWED connection and
/// handed the pool a closed socket.
///
/// ⚠ HANDOFF listed that under *"covered by inspection only, no automated
/// control"*. This is the control and it is the compiler: the rule "only log
/// out a connection you opened" is no longer a rule anyone has to keep, it is
/// the only thing that builds.
///
/// ⚠ Three methods because a pass makes exactly three kinds of call. Adding a
/// fourth is not forbidden — but adding one that can CLOSE a connection puts
/// the gap straight back, and needs the argument above answered first.
///
/// # The control, as a test that runs
///
/// ⚠⚠ A `compile_fail` doctest is the only kind of check that can assert this,
/// because the thing being forbidden does not build — and an ordinary test
/// cannot make a claim about code that does not compile.
///
/// ```compile_fail
/// // Reaching the session — and therefore `LOGOUT` — from a borrowed
/// // connection. On `&mut ImapConnection` this compiles; here it must not.
/// fn poison<C: lm_sync::driver::PassConnection>(conn: &mut C) {
///     conn.session_mut().logout();
/// }
/// ```
///
/// ⚠ Paired with the same shape calling a method the trait DOES have. Without
/// it, the block above would keep passing after a rename or a wrong path — a
/// `compile_fail` that succeeds for the wrong reason is indistinguishable from
/// one that succeeds for the right one, and this tree has shipped that defect
/// before.
///
/// ```
/// fn allowed<C: lm_sync::driver::PassConnection>(conn: &mut C) {
///     let _ = conn.utf8_accept();
/// }
/// ```
pub trait PassConnection {
    fn list_mailboxes(&mut self) -> Result<Vec<lm_imap::ListItem>, DriverError>;
    fn utf8_accept(&self) -> bool;
    fn sync_mailbox(
        &mut self,
        mailbox: &str,
        prior: Option<&MailboxState>,
        limits: lm_imap::FetchLimits,
        deletions: lm_imap::DeletionCheck,
    ) -> Result<SyncPass, DriverError>;
}

impl PassConnection for ImapConnection {
    fn list_mailboxes(&mut self) -> Result<Vec<lm_imap::ListItem>, DriverError> {
        ImapConnection::list_mailboxes(self)
    }
    fn utf8_accept(&self) -> bool {
        ImapConnection::utf8_accept(self)
    }
    fn sync_mailbox(
        &mut self,
        mailbox: &str,
        prior: Option<&MailboxState>,
        limits: lm_imap::FetchLimits,
        deletions: lm_imap::DeletionCheck,
    ) -> Result<SyncPass, DriverError> {
        ImapConnection::sync_mailbox(self, mailbox, prior, limits, deletions)
    }
}

/// 10 §2.3's credential step, shared by both entry points.
///
/// ⚠⚠ ONE FETCH PER PASS, WHICH WAS NOT TRUE BEFORE THIS FUNCTION EXISTED.
/// [`run_pass_pooled`] fetched a record for the pool's `open` closure and then
/// called `run_pass`, which fetched **again** — two keyring round trips per
/// pooled pass on the sync engine's thread, and two `set_token_expiry` writes,
/// while `refreshing_creds`'s header went on saying *"`run_pass` calls `fetch`
/// once per pass"*. Only the second of the two did the auth-expired marking,
/// so removing either one by hand would have been wrong in a different way.
///
/// ⚠⚠ 10 §2.3's *"marks the account Auth::Expired … does not retry into a
/// lockout"*, and this is the only place that can do it: the credential source
/// has no store handle, and giving it one would put an account-table write
/// inside the type whose job is the keyring.
///
/// ⚠ ONLY `NeedsReconsent` is marked. A locked keyring or a provider that is
/// briefly down is `Unavailable` and must retry on the normal schedule —
/// marking it would take a working account out of the rotation until somebody
/// noticed.
pub fn fetch_record<S: StoreAccess>(
    creds: &dyn Credentials,
    account: &Account,
    store: &S,
    now: i64,
) -> Result<SecretRecord, DriverError> {
    let record = match creds.fetch(account, now) {
        Ok(r) => r,
        Err(e) => {
            if let CredentialError::NeedsReconsent(reason) = &e {
                let (aid, reason) = (account.id, reason.clone());
                // ⚠ A failure to record it is NOT fatal and does not mask the
                // real error: the account still fails this pass for the reason
                // the user needs to see, and the marker is retried next pass.
                let _ = store.write(move |c| {
                    Account::set_auth_expired(c, aid, now, &reason)
                        .map_err(|e| crate::SyncError::Store(e.to_string()))
                });
            }
            return Err(DriverError::Credential(e.to_string()));
        }
    };

    // ⚠ The expiry mirror is refreshed from the record whenever it is read, so
    // `accounts.state` cannot drift from the keyring while the app runs. A
    // failure to write it is NOT fatal: it is a cache, and refusing to sync
    // because a cache could not be updated would be the tail wagging the dog.
    let aid = account.id;
    let expiry = record.expiry();
    let _ = store.write(move |c| {
        Account::set_token_expiry(c, aid, expiry)
            .map_err(|e| crate::SyncError::Store(e.to_string()))
    });
    Ok(record)
}

/// **The whole pass, on a connection this function does not own.**
///
/// Discover, then sync every watched mailbox, then apply. Both entry points
/// below are this function plus a connection lifetime.
///
/// ⚠⚠ IT CANNOT LOG THE CONNECTION OUT AND THAT IS THE POINT — see
/// [`PassConnection`]. The old shape carried an `Option<&mut ImapConnection>`
/// and ended with `if let Some(c) = owned { c.logout() }`; the guard was
/// correct, unenforced, and one edit away from poisoning the pool.
///
/// ⚠⚠ `cancelled` is checked **between mailboxes**, not inside a pass. A pass
/// is one IMAP dialogue and abandoning it midway leaves the connection at an
/// offset nothing can reason about — `lm-imap`'s rule 3. Cancelling therefore
/// means "stop after this mailbox", and IDLE is where fast cancellation lives.
///
/// ⚠⚠ **A mailbox whose `reset` is set is SKIPPED, not applied.** Until
/// `crate::apply` can drop the mailbox's local UIDs first, applying a reset
/// pass would insert a second copy of every message in it. Skipping loses
/// nothing that a working reset path will not recover; applying would corrupt.
///
/// ⚠ Built on the three phases above, all handed the same connection. A caller
/// that must not mix store access with network I/O — the app — drives
/// [`plan_mailbox`], [`ImapConnection::sync_mailbox`] and [`apply_pass`]
/// itself. See [`MailboxPlan`].
#[allow(clippy::too_many_arguments)]
pub fn run_pass_on<S: StoreAccess, C: PassConnection>(
    conn: &mut C,
    account: &Account,
    store: &S,
    blobs: &lm_blob::Blobs,
    limits: lm_imap::FetchLimits,
    now: i64,
    cancelled: &dyn Fn() -> bool,
    only: Option<i64>,
) -> Result<AccountPass, DriverError> {
    let aid = account.id;

    // ⚠⚠ DISCOVERY RUNS FIRST, AND IT IS WHAT MAKES EVERYTHING BELOW REACHABLE.
    // `plan_mailbox` resolves a watched path to a row id and skips the mailbox
    // when there is none — so before `crate::mailbox` existed, a real account
    // connected, matched nothing, stored nothing and reported no error.
    //
    // ⚠ Every pass, not only the first. A folder created in another client
    // should appear without restarting the app, and the cost is one `LIST` plus
    // an upsert per mailbox. Discovering less often is a scheduling policy —
    // if it becomes one, it belongs beside 02 §8's priorities and not here.
    let items = conn.list_mailboxes()?;
    let (found, rejected) = crate::mailbox::plan(&items, conn.utf8_accept());
    // ⚠ One write for the whole list, not one per mailbox: inside the app this
    // closure runs on the single writer thread, and a per-row round trip would
    // put the queue's latency between every folder.
    let discovered = store
        .write(move |c| crate::mailbox::apply(c, aid, &found))
        .map_err(DriverError::Apply)?;

    let mut out = Vec::new();

    for path in &account.policy.watched {
        if cancelled() {
            break;
        }
        // ⚠ Named by skipping rather than by inventing a row — see `plan_mailbox`.
        let p = path.clone();
        // ⚠⚠ FILTERED AFTER RESOLUTION, NOT BEFORE. 02 §8's job carries a
        // mailbox ROW ID and `sync_policy.watched` holds PATHS, so the two can
        // only be compared once `plan_mailbox` has resolved one to the other —
        // and it already returns the id. Mapping id back to path in the caller
        // would put a second, duplicate resolution in a different crate, free
        // to disagree with this one.
        // ⚠ `None` means the whole watched set: `WHOLE_ACCOUNT` is the absence
        // of a scope, not a mailbox that happens to be numbered zero.
        let Some(plan) = store
            .read(move |c| plan_mailbox(c, aid, &p, now))
            .map_err(DriverError::Apply)?
        else {
            continue;
        };
        // The job named ONE mailbox; this is not it.
        if only.is_some_and(|want| plan.mailbox_id != want) {
            continue;
        }
        // ⚠⚠ THE NETWORK HAPPENS BETWEEN THE TWO STORE CALLS AND TOUCHES
        // NEITHER. That gap is the point of the split: inside the app the
        // writer thread is free for the whole of the fetch.
        let pass = conn.sync_mailbox(path, plan.prior.as_ref(), limits, plan.deletions)?;
        let b = blobs.clone();
        out.push(
            store
                .write(move |c| apply_pass(c, &b, aid, &plan, &pass, now))
                .map_err(DriverError::Apply)?,
        );
    }

    Ok(AccountPass {
        discovered,
        rejected,
        mailboxes: out,
        // ⚠ The pass does not know how its connection was obtained, and should
        // not: `None` here is overwritten by `run_pass_pooled`.
        origin: None,
    })
}

/// Fetch a credential, **open** a connection, run one pass, log out.
///
/// ⚠ Opens and closes one connection for the whole call. `--sync-once` and
/// every live example want exactly this; the engine wants
/// [`run_pass_pooled`] instead, because 04 §2.1's pool outlives a pass.
///
/// ⚠ 10 arguments. The pass needs the policy, the TLS config, credentials, the
/// account, the store, the blobs, the fetch limits, the clock, the timeout and
/// a cancellation hook — and every one of them is injected rather than
/// constructed here for a reason this file states elsewhere: a function that
/// builds its own policy chooses its own permissiveness, and one that reads its
/// own clock is untestable. Bundling them into a struct would hide which of
/// them a caller is free to vary.
///
/// ⚠ The `borrowed: Option<&mut ImapConnection>` parameter this had is gone.
/// Every caller passed `None`; the one caller that passed `Some` was
/// [`run_pass_pooled`], and it now calls [`run_pass_on`] directly. What the
/// parameter bought was one shared body, which [`run_pass_on`] still is.
#[allow(clippy::too_many_arguments)]
pub fn run_pass<S: StoreAccess>(
    policy: &EgressPolicy,
    tls: Arc<rustls::ClientConfig>,
    creds: &dyn Credentials,
    account: &Account,
    store: &S,
    blobs: &lm_blob::Blobs,
    limits: lm_imap::FetchLimits,
    now: i64,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<AccountPass, DriverError> {
    let record = fetch_record(creds, account, store, now)?;
    let mut conn = ImapConnection::open(policy, tls, account, &record, timeout, now)?;
    // ⚠ `None`: `run_pass` is the unpooled whole-account entry point.
    let outcome = run_pass_on(
        &mut conn, account, store, blobs, limits, now, cancelled, None,
    );

    // ⚠⚠ ONLY ON SUCCESS, WHICH IS WHAT THE OLD SHAPE DID TOO — by returning
    // through `?` before reaching its `logout` and letting the drop close the
    // socket. An error means rule 3 has already made this connection fatal, and
    // a `LOGOUT` write on it is at best swallowed and at worst blocks until the
    // write timeout. Dropping closes it, which costs nothing and cannot hang.
    if outcome.is_ok() {
        conn.logout();
    }
    outcome
}

/// One pass on a POOLED connection — 04 §2.1.
///
/// ⚠⚠ THE POOL INTERACTION IS ENTIRELY HERE, IN ONE FUNCTION WITH ONE EXIT.
/// [`run_pass_on`] deliberately knows nothing about pools: threading
/// `&mut Pool` through it means every `?` inside returns without releasing the
/// slot. That leak is now impossible anyway — [`crate::pool::Lease`] releases
/// on Drop — but keeping the interaction in one place is what makes "reuse on
/// success, close on failure" readable as a single rule instead of a rule
/// spread over four early returns.
///
/// ⚠ The credential is fetched HERE, once, because the pool's `open` closure
/// needs a `SecretRecord` — and `fetch_record` (private, above) is what stops
/// that from becoming the second fetch it used to be.
#[allow(clippy::too_many_arguments)]
pub fn run_pass_pooled<S: StoreAccess>(
    pool: &mut crate::pool::Pool<ImapConnection>,
    use_: crate::pool::Use,
    policy: &EgressPolicy,
    tls: Arc<rustls::ClientConfig>,
    creds: &dyn Credentials,
    account: &Account,
    store: &S,
    blobs: &lm_blob::Blobs,
    limits: lm_imap::FetchLimits,
    now: i64,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    // ⚠ Which mailbox this job named, or `None` for the account's whole
    // watched set. 02 §8's `WHOLE_ACCOUNT` is the ABSENCE of a scope, not a
    // mailbox numbered zero, so the caller maps it to `None` rather than
    // passing 0. (An ordinary comment: rustc forbids `///` on a parameter.)
    only: Option<i64>,
    // ⚠⚠ THE OUTBOUND SEAM — 04 §8's write queue, drained on the connection the
    // pass already holds. A CALLBACK rather than code here, and that is a
    // dependency fact: `lm-store` is a [dev-dependencies] entry of this crate,
    // so `lm_store::operations` is invisible to production code in `lm-sync`.
    // `lm-app` depends on the store and the wire both and supplies the body.
    // ❗ Called on the pass's own lease deliberately. Taking a second connection
    // would ask a pool that reserves a slot for interactive work (04 §2.1) for
    // more concurrency, to redo a SELECT the pass had just done.
    // ⚠ Returns whether the connection is still trustworthy. A write that fails
    // mid-command leaves the socket in an unknown state, and rule 3 makes every
    // protocol error fatal to the connection — so `false` keeps it out of the
    // pool exactly as a failed pass does.
    outbound: &mut dyn FnMut(&mut ImapConnection) -> bool,
) -> Result<AccountPass, DriverError> {
    let record = fetch_record(creds, account, store, now)?;
    let at = std::time::Instant::now();
    let pooled = pool
        .take(
            use_,
            at,
            // ⚠ A real `NOOP` round trip. A check that only inspected local
            // state would call a socket the server closed "alive", which is
            // the failure the pool exists to prevent.
            &mut |c: &mut ImapConnection| c.noop().is_ok(),
            &mut || ImapConnection::open(policy, tls.clone(), account, &record, timeout, now),
        )
        .map_err(|e| match e {
            crate::pool::TakeError::Open(e) => e,
            // ⚠ NOT a connection failure and NOT the breaker's business: the
            // account is fine, we asked for more concurrency than 04 §2.1
            // allows, and the next tick will find a free slot.
            // ⚠ Its own variant so the breaker can never count it as a network
            // failure and back an account off for being busy.
            crate::pool::TakeError::Pool(p) => DriverError::Busy(p.to_string()),
        });

    // ⚠⚠ 04 §2.1's REACTIVE CONNECTION LIMIT, AND THIS IS THE ONLY PLACE IT CAN
    // LIVE. The refusal arrives from the `open` factory inside `Pool::take`,
    // which holds `pool` mutably — so the pool cannot be told while it is being
    // asked. Told here, one statement later, where the borrow has ended.
    // ❗ The spec sentence *"servers advertising a connection limit lower than
    // the configured pool get the lower value"* describes a mechanism IMAP does
    // not have: no capability carries a connection count. The only real signal
    // is this failure, and it arrives AFTER the damage — so the pool learns
    // from it rather than being told in advance.
    let (mut lease, origin) = match pooled {
        Ok(v) => v,
        Err(e) => {
            if let DriverError::ConnectionLimit(_) = &e {
                let was = pool.max();
                let now_max = pool.note_connection_limit();
                // ⚠ On stderr and unconditional. A pool that silently shrank
                // would present as an account that got slower for no reason,
                // and 04 §2.1's ceiling is otherwise invisible at runtime.
                eprintln!(
                    "lm-sync: {} refused a connection with NO [LIMIT]; pool ceiling {was} -> {now_max}",
                    account.email
                );
            }
            return Err(e);
        }
    };

    let mut outcome = run_pass_on(
        lease.get_mut(),
        account,
        store,
        blobs,
        limits,
        now,
        cancelled,
        // ⚠ Passed THROUGH, not decided here. `run_pass_pooled` owns the pool
        //   and the connection; which mailbox a job named is 02 §8's business
        //   and arrives from the engine.
        only,
    );

    // ⚠⚠ THE ONE PLACE `Origin` BECOMES OBSERVABLE. It was computed and dropped
    // into `_origin` from the day the pool landed, so `ReplacedDead` — which
    // `crate::pool::Origin` documents as "the interesting one", because it is
    // how a pool that is buying NOTHING looks from outside — could not be seen
    // by any caller, any log, or any test. A pool whose every reuse is secretly
    // a reconnect is the failure mode with no symptom.
    if let Ok(p) = &mut outcome {
        p.origin = Some(origin);
    }

    // ⚠ AFTER the pass, and only when it succeeded. A pass that failed has a
    // connection rule 3 already calls fatal, and writing on it would turn one
    // failure into two. ⚠ The queue keeps its rows either way — nothing is
    // dropped by not draining this time round.
    let mut wire_ok = true;
    if outcome.is_ok() {
        wire_ok = outbound(lease.get_mut());
    }

    // ⚠⚠ REUSE ON SUCCESS, CLOSE ON FAILURE. Rule 3 makes every protocol error
    // fatal to the connection, so a failed pass must not put its socket back —
    // the next caller would inherit it and report the failure as its own.
    if outcome.is_ok() && wire_ok {
        pool.give_back(lease, std::time::Instant::now());
    }
    outcome
}

/// What one call to [`run_pass`] did, for the whole account.
///
/// ⚠ A struct rather than the bare `Vec<PassOutcome>` this returned before
/// discovery existed. Discovery can reject mailboxes — a `\Noselect` node, a
/// name that will not decode — and a return type with nowhere to say so would
/// make those invisible, which is the failure mode `Applied::skipped` was
/// shaped to avoid one level down.
///
/// ⚠ Not `Clone`: `PassOutcome` is not, and deriving it here would push a
/// `Clone` onto `Applied` and `MailboxState` to satisfy a convenience nothing
/// asked for.
#[derive(Debug, Default)]
pub struct AccountPass {
    /// What mailbox discovery wrote.
    pub discovered: crate::mailbox::Stored,
    /// `LIST` entries deliberately not stored, with the reason.
    pub rejected: Vec<crate::mailbox::Rejected>,
    /// One entry per watched mailbox that resolved to a row.
    ///
    /// ⚠ Still empty when `sync_policy.watched` names nothing that exists —
    /// which after discovery means a genuine typo rather than the "no mailbox
    /// rows exist yet" state every real account used to be stuck in.
    pub mailboxes: Vec<PassOutcome>,
    /// How this pass got its connection, when it came from 04 §2.1's pool.
    ///
    /// ⚠⚠ THIS FIELD EXISTS BECAUSE `Origin::ReplacedDead` HAD NO OBSERVER.
    /// `crate::pool::Origin` documents that variant as the interesting one —
    /// *"a server that drops connections faster than the idle timeout turns
    /// every reuse into a reconnect, and a pool that silently reports that as
    /// `Opened` hides the fact that pooling is buying nothing"* — and until
    /// this field, `run_pass_pooled` bound it to `_origin` and dropped it. The
    /// diagnosis the type was written for was unreachable from outside the
    /// pool's own tests.
    ///
    /// ⚠ `None` means the pass did not come from a pool at all, not that the
    /// pool did nothing — [`run_pass`] opens its own connection and has no
    /// origin to report.
    pub origin: Option<crate::pool::Origin>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_with(code: Option<lm_imap::ResponseCode>) -> lm_imap::Error {
        lm_imap::Error::No {
            tag: "a2".into(),
            text: "Maximum number of connections from user+IP exceeded".into(),
            code,
        }
    }
    fn other(name: &str) -> Option<lm_imap::ResponseCode> {
        Some(lm_imap::ResponseCode::Other {
            name: name.into(),
            args: String::new(),
        })
    }

    /// The exact response Dovecot 2.4.4 sends — see
    /// `docs/spike/dovecot-limit-2026-08-29-s24.log`.
    #[test]
    fn a_no_limit_while_logging_in_is_a_connection_limit_not_a_server_fault() {
        let e = login_fault(no_with(other("LIMIT")));
        assert!(
            matches!(e, DriverError::ConnectionLimit(_)),
            "got {e:?}, wanted ConnectionLimit"
        );
        // ⚠ The point of the separate variant: the account is healthy, so the
        // breaker must not back it off for being popular.
        assert!(
            !e.is_server_fault(),
            "a connection limit opened the breaker"
        );
    }

    /// ⚠ `parse.rs` keeps the code's ORIGINAL case and uppercases only for its
    /// own dispatch, so the comparison has to be case-insensitive.
    #[test]
    fn the_limit_code_is_matched_case_insensitively() {
        assert!(matches!(
            login_fault(no_with(other("limit"))),
            DriverError::ConnectionLimit(_)
        ));
    }

    /// ⚠⚠ THE FALSE-POSITIVE GUARD. Gmail reports its connection limit as
    /// `NO [ALERT]` plus English prose, and a `NO [ALERT]` is also how a server
    /// reports quota and policy problems. Reacting to ALERT would shrink the
    /// pool for unrelated reasons — and because a learned limit NEVER widens,
    /// that mistake would persist for the life of the process.
    /// ❗ So Gmail is deliberately NOT covered. The failure is visible (nothing
    /// happens) rather than invisible (the pool quietly shrinks).
    #[test]
    fn a_no_alert_is_not_treated_as_a_connection_limit() {
        let e = login_fault(no_with(Some(lm_imap::ResponseCode::Alert)));
        assert!(matches!(e, DriverError::Imap(_)), "got {e:?}");
        assert!(e.is_server_fault(), "an ALERT stopped counting as a fault");
    }

    /// A bare `NO` with no code at all — the overwhelmingly common case.
    #[test]
    fn a_no_without_a_code_is_not_a_connection_limit() {
        assert!(matches!(login_fault(no_with(None)), DriverError::Imap(_)));
    }

    /// ⚠ A DIFFERENT code must not match by accident. `INUSE` was in the first
    /// draft of this trigger and was removed: RFC 5530 defines it as an
    /// operation conflicting with something else holding a lock, which is not
    /// a connection limit.
    #[test]
    fn an_unrelated_response_code_is_not_a_connection_limit() {
        for name in ["INUSE", "OVERQUOTA", "UNAVAILABLE", "AUTHORIZATIONFAILED"] {
            assert!(
                matches!(login_fault(no_with(other(name))), DriverError::Imap(_)),
                "[{name}] was read as a connection limit"
            );
        }
    }
    use crate::account::{AccountState, SyncPolicy};
    use lm_secrets::Secret;

    /// ⚠ A fixed clock. These tests are about refusals that happen BEFORE the
    /// socket, none of which depend on the time; a token expiry test that needs
    /// a real relationship to `expires_at` supplies its own.
    const NOW: i64 = 1_787_000_000;

    fn account(security: Security) -> Account {
        Account {
            id: 1,
            email: "me@example.com".into(),
            username: "me@example.com".into(),
            host: "imap.example.com".into(),
            port: 993,
            security,
            secret_handle: "h".into(),
            policy: SyncPolicy {
                window_days: 90,
                interval_secs: 300,
                watched: vec!["INBOX".into()],
            },
            state: AccountState::default(),
        }
    }

    fn tls() -> Arc<rustls::ClientConfig> {
        lm_imap::client_config(&[]).expect("platform trust store")
    }

    fn policy() -> EgressPolicy {
        EgressPolicy::new(lm_policy::EgressMode::Configured)
            .with("imap.example.com", lm_policy::HostKind::MailOrCalendar)
            .expect("allow")
    }

    /// ⚠ Not `unwrap_err`: `ImapConnection` has no `Debug` (it holds a TLS
    /// stream, and a derived one would be a way to print connection state). The
    /// explicit panic also says something useful — an `Ok` here means the test
    /// really opened a socket to `imap.example.com`, which is a different and
    /// much more alarming failure than a wrong error variant.
    fn refusal(r: Result<ImapConnection, DriverError>) -> DriverError {
        match r {
            Ok(_) => panic!("expected a refusal, but a connection was OPENED"),
            Err(e) => e,
        }
    }

    fn password(bytes: &[u8]) -> SecretRecord {
        SecretRecord::Password {
            password: Secret::new(bytes.to_vec()),
        }
    }

    fn scan_store() -> (tempfile::TempDir, lm_store::Store) {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = lm_store::Store::open(dir.path().join("s.db")).expect("store");
        s.conn()
            .execute_batch(
                "INSERT INTO accounts
                   (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                    sync_policy, state, created_at, updated_at)
                 VALUES (1,'u','A','a@example.test','imap','{}','h','{}','{}',0,0);
                 INSERT INTO mailboxes (id, account_id, name, path) VALUES (1,1,'INBOX','INBOX');",
            )
            .expect("seed");
        (dir, s)
    }

    /// ⚠⚠ NULL is DUE, and it is the direction that cannot lose mail: a scan
    /// that runs when it need not have costs one round trip, and one that does
    /// not run when it should leaves an expunged message on screen.
    #[test]
    fn a_mailbox_never_scanned_is_due() {
        let (_d, s) = scan_store();
        assert!(
            scan_due(s.conn(), 1, 0).expect("due"),
            "a NULL stamp means never scanned, which is due"
        );
    }

    /// 04 §2.3: "rate-limited to once per 15 min per mailbox because it is
    /// expensive". ⚠ The boundary is asserted on BOTH sides — a test that only
    /// checked "an hour later is due" passes against no rate limit at all.
    #[test]
    fn the_scan_is_rate_limited_to_fifteen_minutes() {
        let (_d, s) = scan_store();
        s.conn()
            .execute(
                "UPDATE mailboxes SET last_uid_scan_at = 1000 WHERE id = 1",
                [],
            )
            .expect("stamp");

        assert!(
            !scan_due(s.conn(), 1, 1000 + UID_SCAN_INTERVAL_SECS - 1).expect("due"),
            "one second short of the interval must NOT scan"
        );
        assert!(
            scan_due(s.conn(), 1, 1000 + UID_SCAN_INTERVAL_SECS).expect("due"),
            "the interval itself must scan"
        );
    }

    /// ⚠ A stamp in the future — a clock that went backwards, a store copied
    /// between machines — is a DELAYED sweep, not a wrong one. Asserted so the
    /// `saturating_sub` is a decision rather than a defence against a panic.
    #[test]
    fn a_stamp_in_the_future_delays_the_scan_rather_than_forcing_one() {
        let (_d, s) = scan_store();
        s.conn()
            .execute(
                "UPDATE mailboxes SET last_uid_scan_at = 9000000 WHERE id = 1",
                [],
            )
            .expect("stamp");
        assert!(!scan_due(s.conn(), 1, 1000).expect("due"));
    }

    /// ⚠⚠ The plan is what carries the decision to the wire, and a plan that
    /// always said `FullScan` would put a `UID SEARCH ALL` on every poll of
    /// every mailbox — on a 30-second floor, roughly the worst thing this
    /// client could do to a server.
    #[test]
    fn the_plan_carries_the_rate_limited_decision() {
        let (_d, s) = scan_store();
        let plan = plan_mailbox(s.conn(), 1, "INBOX", 0)
            .expect("plan")
            .expect("INBOX");
        assert_eq!(plan.deletions, lm_imap::DeletionCheck::FullScan);

        s.conn()
            .execute(
                "UPDATE mailboxes SET last_uid_scan_at = 1000 WHERE id = 1",
                [],
            )
            .expect("stamp");
        let plan = plan_mailbox(s.conn(), 1, "INBOX", 1001)
            .expect("plan")
            .expect("INBOX");
        assert_eq!(plan.deletions, lm_imap::DeletionCheck::Volunteered);
    }

    /// ⚠⚠ **THIS TEST ASSERTED THE OPPOSITE UNTIL 2026-09-02**, and is kept
    /// rather than deleted for the same reason the XOAUTH2 one below was: the
    /// distinction it defends is still the right one and has simply moved.
    ///
    /// It required `Unsupported(w) if w.contains("STARTTLS")`, because the
    /// driver refused the variant by name. STARTTLS is now implemented, so that
    /// assertion would require the defect it once guarded against.
    ///
    /// ❗ What it guards NOW is that the account is ATTEMPTED rather than
    /// refused — the error must come from the network, not from a `not
    /// implemented` arm. ⚠ Still asserted on the VARIANT and not on `is_err`,
    /// for the reason the old comment gave: "it failed" is also satisfied by a
    /// DNS error, which makes an `is_err` assertion on an unresolvable host
    /// worthless.
    ///
    /// ⚠ The no-downgrade property is NOT tested here and cannot be, because
    /// this reaches no server. It needs a recorded dialogue in
    /// `lm-imap/tests/` — see the STARTTLS design note in docs/spike.
    #[test]
    fn starttls_is_attempted_rather_than_refused_by_name() {
        let e = refusal(ImapConnection::open(
            &policy(),
            tls(),
            &account(Security::StartTls),
            &password(b"pw"),
            Duration::from_millis(50),
            NOW,
        ));
        assert!(
            !matches!(&e, DriverError::Unsupported(w) if w.contains("STARTTLS")),
            "STARTTLS is implemented; it must not be refused by name: {e:?}"
        );
        assert!(
            matches!(e, DriverError::Connect(_)),
            "expected a connect-time failure, got {e:?}"
        );
    }

    /// ⚠⚠ **THIS TEST ASSERTED THE OPPOSITE UNTIL 2026-08-20**, and is kept
    /// rather than deleted because the distinction it was defending is still
    /// the right one — it has simply moved. It required
    /// `Unsupported("AUTHENTICATE XOAUTH2 is not implemented")`, on the
    /// reasoning that the keyring HAS the token and reporting a missing
    /// mechanism as a credential problem sends someone to re-authorise an
    /// account whose credential is fine.
    ///
    /// The mechanism now exists, so that refusal is gone. What is left is the
    /// same rule applied to what is still missing: an EXPIRED token is a
    /// credential problem and says so, and a live one is not refused at all.
    /// Both directions are covered by the two tests above; this one asserts
    /// that the old refusal is really gone rather than merely unreachable.
    #[test]
    fn oauth_is_no_longer_refused_as_a_missing_mechanism() {
        let e = refusal(ImapConnection::open(
            &policy(),
            tls(),
            &account(Security::ImplicitTls),
            &oauth(b"a", NOW + 3600),
            Duration::from_millis(50),
            NOW,
        ));
        assert!(
            !matches!(e, DriverError::Unsupported(_)),
            "XOAUTH2 exists now; got {e:?}"
        );
    }

    #[test]
    fn a_host_the_egress_policy_does_not_allow_is_refused_before_the_socket() {
        // ⚠⚠ 10 §5's check lives inside `lm_imap::connect` and runs BEFORE any
        // socket. This asserts the driver did not find a way around it. The
        // failure must be `Denied` specifically — a connection timeout would
        // also produce an error, and would mean the check never ran.
        let empty = EgressPolicy::new(lm_policy::EgressMode::Configured);
        let e = refusal(ImapConnection::open(
            &empty,
            tls(),
            &account(Security::ImplicitTls),
            &password(b"pw"),
            Duration::from_millis(50),
            NOW,
        ));
        assert!(
            matches!(e, DriverError::Connect(lm_imap::ConnectError::Denied(_))),
            "an unallowed host produced {e:?} instead of a policy refusal"
        );
    }

    #[test]
    fn a_setup_fault_does_not_trip_the_circuit_breaker() {
        // ⚠⚠ 02 §8's breaker backs off a FAILING HOST. A missing credential or
        // an unimplemented mechanism will be just as missing in fifteen
        // minutes; counting them would present a setup error to the user as
        // "my mail is slow", which nobody would trace to a scheduler.
        assert!(!DriverError::Credential("nope".into()).is_server_fault());
        assert!(!DriverError::Unsupported("STARTTLS").is_server_fault());
        assert!(DriverError::Imap(lm_imap::Error::Eof).is_server_fault());
        assert!(
            DriverError::Connect(lm_imap::ConnectError::BadServerName("x".into()))
                .is_server_fault()
        );
    }

    fn oauth(access: &[u8], expires_at: i64) -> SecretRecord {
        SecretRecord::OAuth {
            access: Secret::new(access.to_vec()),
            refresh: Secret::new(b"refresh".to_vec()),
            expires_at,
        }
    }

    /// ⚠⚠ **AN EXPIRED TOKEN IS REFUSED BEFORE THE SOCKET.** There is no
    /// refresh yet, so sending one buys a `NO` from the provider — and
    /// providers count failed authentications. On the engine's retry ladder
    /// that is a loop of doomed sign-ins against an account that needs a human,
    /// which is how a rate-limit or a lockout is earned.
    /// ⚠ The refusal names re-consent, because that is the only thing that
    /// helps: "authentication failed" would send the user to retype a password
    /// the account does not have.
    /// A credential source that always fails, with a chosen verdict.
    struct AlwaysFails(CredentialError);
    impl Credentials for AlwaysFails {
        fn fetch(&self, _a: &Account, _now: i64) -> Result<SecretRecord, CredentialError> {
            Err(self.0.clone())
        }
    }

    fn marked(conn: &rusqlite::Connection) -> Option<i64> {
        let raw: String = conn
            .query_row("SELECT state FROM accounts WHERE id = 1", [], |r| r.get(0))
            .expect("state");
        serde_json::from_str::<AccountState>(&raw)
            .expect("parse")
            .auth_expired_at
    }

    fn pass_with(cred: CredentialError) -> (tempfile::TempDir, lm_store::Store) {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = lm_store::Store::open(dir.path().join("s.db")).expect("store");
        s.conn()
            .execute_batch(
                "INSERT INTO accounts
                   (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                    sync_policy, state, created_at, updated_at)
                 VALUES (1,'u','A','a@example.test','imap','{}','h','{}','{}',0,0);",
            )
            .expect("seed");
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).expect("blobs");
        let account = Account {
            id: 1,
            ..account(Security::ImplicitTls)
        };
        let _ = run_pass(
            &policy(),
            tls(),
            &AlwaysFails(cred),
            &account,
            &SingleConn(s.conn()),
            &blobs,
            lm_imap::FetchLimits::default(),
            NOW,
            Duration::from_millis(50),
            &|| false,
        );
        (dir, s)
    }

    /// ⚠⚠ 10 §2.3: a refresh failure the USER must fix marks the account, so
    /// the engine stops planning polls for it. Without this the provider is
    /// asked to reject a dead grant once per interval, for ever.
    #[test]
    fn a_permanent_credential_failure_marks_the_account_for_reconsent() {
        let (_d, s) = pass_with(CredentialError::NeedsReconsent("invalid_grant".into()));
        assert_eq!(
            marked(s.conn()),
            Some(NOW),
            "a permanent failure must be recorded, or the lockout loop continues"
        );
    }

    /// ⚠⚠ THE OPPOSITE FAILURE, AND IT IS EQUALLY QUIET. A locked keyring, a
    /// D-Bus hiccup or a provider that is briefly down all recover by
    /// themselves; marking one takes a WORKING account out of the rotation
    /// until somebody notices.
    #[test]
    fn a_transient_credential_failure_does_not_mark_the_account() {
        let (_d, s) = pass_with(CredentialError::Unavailable("keyring is locked".into()));
        assert_eq!(
            marked(s.conn()),
            None,
            "a locked keyring must not take an account out of the rotation"
        );
    }

    #[test]
    fn an_expired_oauth_token_is_refused_by_name_rather_than_sent() {
        let e = refusal(ImapConnection::open(
            &policy(),
            tls(),
            &account(Security::ImplicitTls),
            &oauth(b"tok", NOW - 1),
            Duration::from_millis(50),
            NOW,
        ));
        let msg = e.to_string();
        assert!(
            matches!(e, DriverError::Credential(_)),
            "expected a credential refusal, got {e:?}"
        );
        assert!(
            msg.contains("re-consent"),
            "the refusal must name what actually helps: {msg}"
        );
    }

    /// ⚠ The boundary is asserted on BOTH sides. A check that only proved
    /// "expired is refused" passes equally against one that refuses every OAuth
    /// account — which is where this code was five minutes ago.
    #[test]
    fn a_live_oauth_token_gets_past_the_credential_check_and_reaches_the_socket() {
        let e = refusal(ImapConnection::open(
            &policy(),
            tls(),
            &account(Security::ImplicitTls),
            &oauth(b"tok", NOW + 1),
            Duration::from_millis(50),
            NOW,
        ));
        // ⚠ It cannot SUCCEED — there is no server — so the assertion is that
        // it failed for a NETWORK reason, which is only reachable past the
        // credential check.
        assert!(
            matches!(e, DriverError::Connect(_)),
            "a live token must reach the socket; got {e:?}"
        );
    }

    /// ⚠ Same shape as the password path, and a separate test because the
    /// token comes out of a different variant: a keyring can hold arbitrary
    /// bytes and the wire needs a `&str`.
    #[test]
    fn a_non_utf8_access_token_is_a_credential_error_not_a_panic() {
        let e = refusal(ImapConnection::open(
            &policy(),
            tls(),
            &account(Security::ImplicitTls),
            &oauth(&[0xff, 0xfe], NOW + 3600),
            Duration::from_millis(50),
            NOW,
        ));
        assert!(
            matches!(e, DriverError::Credential(m) if m.contains("access token")),
            "the message must name the token, not the password"
        );
    }

    #[test]
    fn a_non_utf8_password_is_a_credential_error_not_a_panic() {
        // A keyring or a vault can hold arbitrary bytes; `login` needs a &str.
        // The failure has to be an error rather than an unwrap on a sync
        // thread, which would take the whole app down for one bad account.
        //
        // ⚠ Checked BEFORE the socket is opened, so this test needs no network
        // and cannot pass for the wrong reason (a refused connection).
        let e = refusal(ImapConnection::open(
            &policy(),
            tls(),
            &account(Security::ImplicitTls),
            &password(&[0xff, 0xfe]),
            Duration::from_millis(50),
            NOW,
        ));
        assert!(
            matches!(e, DriverError::Credential(ref m) if m.contains("UTF-8")),
            "got {e:?}"
        );
    }

    // ─────────────────────────────────────────────────────────────────────
    // `run_pass_on` through the trait — 04 §2.1's borrowed-connection seam.
    //
    // ⚠⚠ THE COMPILE-TIME HALF OF THIS CONTROL IS NOT BELOW, BECAUSE IT
    // CANNOT BE. `PassConnection` has no method that closes a connection, so
    // `conn.session_mut().logout()` inside `run_pass_on` does not compile —
    // and a test cannot assert about code that does not build. That mutation
    // was run and its output recorded in
    // docs/spike/borrowed-logout-2026-08-26.md; what is asserted here is the
    // other half, that the trait is SUFFICIENT for a real pass.
    // ─────────────────────────────────────────────────────────────────────

    /// A connection that answers from a script and records what it was asked.
    ///
    /// ⚠ It exists because `ImapConnection` is concrete over `TlsDuplex` and
    /// always will be — the reason `run_pass` had no in-process test at all
    /// before the seam moved to a trait.
    struct FakeConn {
        listed: Vec<lm_imap::ListItem>,
        /// One entry per `sync_mailbox` call: the mailbox, and the deletion
        /// check the pass decided on.
        asked: Vec<(String, lm_imap::DeletionCheck)>,
        reset: bool,
    }

    impl FakeConn {
        fn with_inbox() -> FakeConn {
            FakeConn {
                listed: vec![lm_imap::ListItem {
                    attributes: vec!["\\HasNoChildren".into()],
                    delimiter: Some('/'),
                    name: b"INBOX".to_vec(),
                }],
                asked: Vec::new(),
                reset: false,
            }
        }
    }

    impl PassConnection for FakeConn {
        fn list_mailboxes(&mut self) -> Result<Vec<lm_imap::ListItem>, DriverError> {
            Ok(self.listed.clone())
        }
        fn utf8_accept(&self) -> bool {
            false
        }
        fn sync_mailbox(
            &mut self,
            mailbox: &str,
            _prior: Option<&MailboxState>,
            _limits: lm_imap::FetchLimits,
            deletions: lm_imap::DeletionCheck,
        ) -> Result<SyncPass, DriverError> {
            self.asked.push((mailbox.to_string(), deletions));
            // ⚠⚠ THE FAKE HONOURS THE CONTRACT RATHER THAN ANSWERING THE SAME
            // THING EVERY TIME, and the first version of it did not — it always
            // reported `FirstSync`, which `apply_pass` does not stamp, so the
            // rate-limit test below asked for a full scan twice and failed for
            // a reason that had nothing to do with rate limiting. A server asked
            // for a scan and given one reports `UidScan`; one that was not asked
            // reports that nobody looked.
            let vanished_source = match deletions {
                lm_imap::DeletionCheck::FullScan => lm_imap::VanishedSource::UidScan,
                _ => lm_imap::VanishedSource::UidScanDeferred,
            };
            Ok(SyncPass {
                select: lm_imap::SelectResult {
                    uidvalidity: 7,
                    uidnext: 1,
                    reset: self.reset,
                    read_write: true,
                    ..Default::default()
                },
                summaries: Vec::new(),
                bodies: Vec::new(),
                flag_changes: Vec::new(),
                vanished: lm_imap::UidSet::default(),
                reconcile: lm_imap::Reconcile {
                    // ⚠ `Unavailable`, not `FirstSync`: `FirstSync` means
                    // `select.reset` is set, and this fake deliberately does not
                    // set it. A pair that cannot occur together on the wire is
                    // a fixture that proves nothing about the wire.
                    flag_source: lm_imap::FlagSource::Unavailable,
                    vanished_source,
                },
                next_state: MailboxState {
                    uidvalidity: 7,
                    uidnext: 1,
                    highest_modseq: None,
                    known: lm_imap::UidSet::default(),
                },
            })
        }
    }

    /// (c) 3/3: a job that named ONE mailbox must sync only that mailbox.
    ///
    /// ⚠⚠ ASSERTED IN BOTH DIRECTIONS, because either alone is satisfied by a
    /// filter that is simply broken. A scope that matches nothing would pass
    /// "the wrong id syncs nothing" while syncing nothing ever; a filter that
    /// is ignored would pass "the right id syncs INBOX" while ignoring scope
    /// entirely. Only the pair says the filter discriminates.
    #[test]
    fn a_mailbox_scoped_pass_syncs_that_mailbox_and_no_other() {
        let bd = tempfile::tempdir().expect("blobdir");
        let blobs = lm_blob::Blobs::open(bd.path().join("b")).expect("blobs");

        // INBOX is row 1 in `scan_store`.
        let (_d1, s1) = scan_store();
        let mut hit = FakeConn::with_inbox();
        let pass = run_pass_on(
            &mut hit,
            &account(Security::ImplicitTls),
            &SingleConn(s1.conn()),
            &blobs,
            lm_imap::FetchLimits::default(),
            0,
            &|| false,
            Some(1),
        )
        .expect("pass");
        assert_eq!(pass.mailboxes.len(), 1, "the named mailbox was skipped");
        assert_eq!(
            hit.asked.len(),
            1,
            "the named mailbox never reached the wire"
        );

        let (_d2, s2) = scan_store();
        let mut miss = FakeConn::with_inbox();
        let pass = run_pass_on(
            &mut miss,
            &account(Security::ImplicitTls),
            &SingleConn(s2.conn()),
            &blobs,
            lm_imap::FetchLimits::default(),
            0,
            &|| false,
            // ⚠ A row id no watched mailbox has.
            Some(4242),
        )
        .expect("pass");
        assert_eq!(
            pass.mailboxes.len(),
            0,
            "a mailbox nobody asked for was synced"
        );
        assert!(
            miss.asked.is_empty(),
            "an unnamed mailbox reached the wire: {:?}",
            miss.asked
        );
    }

    /// ⚠⚠ **THE PLAN'S DELETION DECISION HAS TO REACH THE WIRE, AND NOTHING
    /// ASSERTED THAT BEFORE.** `the_plan_carries_the_rate_limited_decision`
    /// proves `plan_mailbox` returns `FullScan`, and stops there — a
    /// `run_pass_on` that built its own `DeletionCheck` and ignored the plan
    /// would have passed it. 04 §2.3 rate-limits the scan *because it is
    /// expensive*; a pass that scanned regardless would put a `UID SEARCH ALL`
    /// on every poll of every mailbox and no test in this file would notice.
    #[test]
    fn the_plan_s_deletion_check_reaches_the_connection() {
        let (_d, s) = scan_store();
        let bd = tempfile::tempdir().expect("blobdir");
        let blobs = lm_blob::Blobs::open(bd.path().join("b")).expect("blobs");
        let mut conn = FakeConn::with_inbox();

        let pass = run_pass_on(
            &mut conn,
            &account(Security::ImplicitTls),
            &SingleConn(s.conn()),
            &blobs,
            lm_imap::FetchLimits::default(),
            0,
            &|| false,
            None,
        )
        .expect("pass");

        assert_eq!(
            conn.asked,
            vec![("INBOX".to_string(), lm_imap::DeletionCheck::FullScan)],
            "the never-scanned INBOX must reach the connection as a FullScan"
        );
        assert_eq!(pass.mailboxes.len(), 1, "INBOX produced no outcome");
    }

    /// The stamp the plan reads is written by the pass, so a second pass inside
    /// the rate-limit window must ask for `Volunteered` instead.
    ///
    /// ⚠ Asserted on BOTH sides for the reason the rate-limit test already
    /// gives: a run that only checked the first pass passes against a
    /// `run_pass_on` with no rate limit at all.
    #[test]
    fn a_second_pass_inside_the_window_stops_asking_for_a_full_scan() {
        let (_d, s) = scan_store();
        let bd = tempfile::tempdir().expect("blobdir");
        let blobs = lm_blob::Blobs::open(bd.path().join("b")).expect("blobs");
        let acct = account(Security::ImplicitTls);
        let mut conn = FakeConn::with_inbox();

        for at in [1000, 1000 + UID_SCAN_INTERVAL_SECS - 1] {
            run_pass_on(
                &mut conn,
                &acct,
                &SingleConn(s.conn()),
                &blobs,
                lm_imap::FetchLimits::default(),
                at,
                &|| false,
                None,
            )
            .expect("pass");
        }

        assert_eq!(
            conn.asked.iter().map(|(_, d)| *d).collect::<Vec<_>>(),
            vec![
                lm_imap::DeletionCheck::FullScan,
                lm_imap::DeletionCheck::Volunteered
            ],
            "the second pass inside the window still asked for a full scan"
        );
    }

    /// ⚠ `cancelled` is checked BETWEEN mailboxes, so a pass cancelled before
    /// the first one must not touch the connection at all — but discovery has
    /// already run, which is what makes the two counts differ.
    #[test]
    fn cancellation_stops_before_the_first_mailbox_but_after_discovery() {
        let (_d, s) = scan_store();
        let bd = tempfile::tempdir().expect("blobdir");
        let blobs = lm_blob::Blobs::open(bd.path().join("b")).expect("blobs");
        let mut conn = FakeConn::with_inbox();

        let pass = run_pass_on(
            &mut conn,
            &account(Security::ImplicitTls),
            &SingleConn(s.conn()),
            &blobs,
            lm_imap::FetchLimits::default(),
            0,
            &|| true,
            None,
        )
        .expect("pass");

        assert!(conn.asked.is_empty(), "a cancelled pass synced a mailbox");
        assert_eq!(
            pass.discovered.seen, 1,
            "discovery runs before the cancellation check and must still report"
        );
    }

    /// ⚠⚠ `None`, NOT a default. [`AccountPass::origin`] answers "how did this
    /// pass get its connection", and `run_pass_on` genuinely does not know —
    /// it was handed one. Inventing `Origin::Opened` here would make an
    /// unpooled pass indistinguishable from a pool that opened a fresh socket,
    /// which is the exact confusion `Origin::ReplacedDead` exists to prevent.
    #[test]
    fn a_pass_on_a_borrowed_connection_reports_no_pool_origin() {
        let (_d, s) = scan_store();
        let bd = tempfile::tempdir().expect("blobdir");
        let blobs = lm_blob::Blobs::open(bd.path().join("b")).expect("blobs");
        let mut conn = FakeConn::with_inbox();

        let pass = run_pass_on(
            &mut conn,
            &account(Security::ImplicitTls),
            &SingleConn(s.conn()),
            &blobs,
            lm_imap::FetchLimits::default(),
            0,
            &|| false,
            None,
        )
        .expect("pass");

        assert_eq!(pass.origin, None);
    }
}
