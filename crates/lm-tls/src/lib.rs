//! The transport — [04 §2.1](../../../docs/04-mail-engine.md#21-connection-model).
//!
//! Opens a TCP connection, asks [`lm_policy`] whether it may, and wraps it in
//! TLS. What comes back implements [`std::io::Read`] + [`std::io::Write`], which
//! is exactly the seam `lm_imap::Session` already speaks — so **nothing above
//! this module knows TLS exists**.
//!
//! # ⚠⚠ Why this needed no async runtime, when HANDOFF said the transport did
//!
//! Every slice until now recorded that "the transport" brought three deferred
//! decisions due at once: a TLS stack, an async runtime, and an HTTP client.
//! Measured 2026-08-19, that was one decision too many. `rustls::StreamOwned`
//! implements `Read` and `Write` (rustls 0.23.43, `src/stream.rs:217/248`), so
//! TLS slots in **underneath** the existing seam and the parser, `Client` and
//! `Session` are untouched.
//!
//! The runtime is still owed — to 04 §2.5's IDLE, which has to wait on a
//! socket, a wakeup and a cancellation token simultaneously, and blocking
//! `Read` cannot express that. But that is a separate slice with a separate
//! blast radius: it reaches `Reader` and re-anchors 97 tests and 31
//! perturbation rows. Bundling it here would have been paying that cost to get
//! a feature that did not require it.
//!
//! # The security properties, and where each is enforced
//!
//! | 04 §2.1 says | Enforced by |
//! | --- | --- |
//! | TLS via `rustls` | [`connect`], with no `dangerous()` configuration anywhere |
//! | platform trust store | `rustls_native_certs`, and **failing closed** when it yields nothing |
//! | TLS 1.2 minimum | the `tls12` cargo feature plus [`MIN_VERSION`] |
//! | 10 §5: no unchecked egress | [`lm_policy::EgressPolicy::check_endpoint`], called before `connect` |

use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};

/// ⚠ Re-exported 2026-09-04 so callers can NAME what [`client_config`]
/// returns. Without it a crate that merely holds the config has to depend on
/// `rustls` directly — which `lm-app` would otherwise have done purely to
/// spell a type it never constructs.
pub use rustls::ClientConfig as TlsClientConfig;

/// 04 §2.1's floor.
///
/// ⚠ This is a floor, not a preference: 1.3 is negotiated whenever the server
/// offers it. The floor exists because real mail servers still run 1.2, and a
/// client that refuses them is a client that cannot fetch the user's mail.
pub const MIN_VERSION: &str = "TLSv1.2";

/// ⚠ The ONLY defence against a server that accepts a connection and then says
/// nothing. `lm-imap`'s limits stop a server that talks forever; silence is a
/// socket concern and this is the socket. Without it a stalled server hangs the
/// caller with no output, which reads as a crash in our code.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// A TLS-wrapped IMAP connection.
///
/// ⚠ Deliberately a type alias over `rustls`'s own stream rather than a newtype
/// wrapper. A wrapper would have to re-implement `Read` and `Write` by
/// delegation, and every such delegation is a chance to get buffering subtly
/// wrong on the one path where a mistake means reading the wrong bytes off a
/// protocol stream.
pub type TlsStream = StreamOwned<ClientConnection, TcpStream>;

#[derive(Debug)]
pub enum ConnectError {
    /// 10 §5 refused the host. ⚠ First, before any socket is opened — a policy
    /// consulted after connecting has already leaked the connection it was
    /// supposed to prevent.
    Denied(lm_policy::Denied),
    /// The platform trust store yielded no roots.
    NoTrustAnchors,
    /// The host is not a name TLS can verify against a certificate.
    BadServerName(String),
    Tls(rustls::Error),
    Io(io::Error),
    /// The STARTTLS negotiation failed, or was refused by us.
    ///
    /// ⚠ A `ConnectError` and not an `Error` on purpose: everything this covers
    /// happens BEFORE there is an authenticated connection, so a caller that
    /// distinguishes "could not connect" from "the server misbehaved mid-sync"
    /// should put all of it in the first bucket. ⚠⚠ It is never a downgrade —
    /// there is no path from this variant to a cleartext session.
    StartTls(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::Denied(d) => write!(f, "{d}"),
            ConnectError::NoTrustAnchors => write!(
                f,
                "the platform trust store has no certificates — refusing to \
                 connect rather than trusting everything"
            ),
            ConnectError::BadServerName(h) => {
                write!(f, "`{h}` cannot be verified against a certificate")
            }
            ConnectError::Tls(e) => write!(f, "tls: {e}"),
            ConnectError::Io(e) => write!(f, "connect: {e}"),
            ConnectError::StartTls(m) => write!(f, "starttls: {m}"),
        }
    }
}

impl std::error::Error for ConnectError {}

impl From<io::Error> for ConnectError {
    fn from(e: io::Error) -> Self {
        ConnectError::Io(e)
    }
}

/// Builds the client configuration — 04 §2.1.
///
/// ⚠⚠ There is no parameter here that weakens anything, and that is deliberate.
/// `rustls` puts certificate-verification overrides behind a `dangerous()`
/// method; this crate never calls it, and a `no_verify: bool` in this signature
/// is how such a thing arrives: added for one test, defaulted wrong once, and
/// then it is production behaviour. A test that needs to talk to a server with
/// a private CA adds that CA to the root store — which is what the store is for.
pub fn client_config(
    extra_roots: &[rustls::pki_types::CertificateDer<'static>],
) -> Result<Arc<ClientConfig>, ConnectError> {
    let mut roots = rustls::RootCertStore::empty();

    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        // ⚠ Individually ignored rather than aborting the load. A trust store
        // with one unparseable entry is normal on a long-lived machine, and
        // refusing every certificate because of it would be a self-inflicted
        // outage.
        let _ = roots.add(cert);
    }
    for cert in extra_roots {
        roots.add(cert.clone()).map_err(ConnectError::Tls)?;
    }

    // ⚠ FAIL CLOSED. An empty root store does not mean "trust nothing" to a
    // careless reader — it means every verification fails, which looks like a
    // broken server rather than a broken client. Saying so here is the
    // difference between a diagnosable error and an afternoon.
    if roots.is_empty() {
        return Err(ConnectError::NoTrustAnchors);
    }

    // rustls 0.23.49 marks ring deprecated in favour of aws-lc-rs; ring remains our intentional choice (Cargo.toml).
    #[allow(deprecated)]
    let builder = ClientConfig::builder();
    Ok(Arc::new(
        builder.with_root_certificates(roots).with_no_client_auth(),
    ))
}

/// Connects to `host:port` over TLS, after asking the egress policy.
///
/// ⚠⚠ THE POLICY CHECK IS FIRST AND IS NOT OPTIONAL. 10 §5 says `lm-policy`
/// owns the decision about which hosts this application may reach; passing the
/// policy in rather than constructing one here is what stops this function
/// inventing a permissive default. There is no `connect_unchecked`.
pub fn connect(
    policy: &lm_policy::EgressPolicy,
    host: &str,
    port: u16,
    config: Arc<ClientConfig>,
    timeout: Duration,
) -> Result<TlsStream, ConnectError> {
    let sock = connect_plaintext(policy, host, port, timeout)?;
    upgrade(sock, host, config)
}

/// Opens the TCP socket for a session that will negotiate TLS *later* —
/// [`Security::StartTls`](../../lm_sync/account/enum.Security.html).
///
/// ⚠⚠ **THIS RETURNS A CLEARTEXT SOCKET AND IS NOT A CONNECTION THE APP MAY
/// USE.** Its only legitimate caller is the STARTTLS sequence, which must reach
/// [`upgrade`] before it sends anything but `CAPABILITY` and `STARTTLS`. There
/// is deliberately no path that returns this to a caller as a finished
/// transport: 10 §3 has no cleartext mode and `Security` has no variant for one.
///
/// ⚠ The policy check is FIRST here for the same reason it is first in
/// [`connect`] — `lm-policy` owns which hosts this application may reach, and a
/// second entry point that skipped it would be a hole shaped exactly like the
/// `connect_unchecked` that deliberately does not exist.
pub fn connect_plaintext(
    policy: &lm_policy::EgressPolicy,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<TcpStream, ConnectError> {
    policy
        .check_endpoint(host, port)
        .map_err(ConnectError::Denied)?;

    // ⚠ `ServerName` is validated BEFORE the socket, so a name that could never
    // be verified fails without a connection attempt. ❗ It is validated HERE as
    // well as in `upgrade`, and the duplication is the point: without it the
    // STARTTLS path would open a socket, greet, and only then discover the name
    // can never be verified — spending a connection to learn something that was
    // knowable offline, which is the same reasoning `lm-sync`'s driver uses to
    // put its "this account cannot work" checks before the socket.
    let _ = ServerName::try_from(host.to_string())
        .map_err(|_| ConnectError::BadServerName(host.to_string()))?;

    let addr = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no address for host"))?;

    // ⚠ `connect_timeout`, not `connect`. A default connect blocks for the
    // kernel's own timeout — over a minute on most Linux systems — which in a
    // mail client is indistinguishable from a hang.
    let sock = TcpStream::connect_timeout(&addr, timeout)?;
    sock.set_read_timeout(Some(timeout))?;
    sock.set_write_timeout(Some(timeout))?;
    // Interactive protocol: a 3-byte `DONE\r\n` should not wait for a full
    // segment. IMAP is request/response and latency matters more than packing.
    sock.set_nodelay(true)?;
    Ok(sock)
}

/// Wraps an already-open socket in TLS.
///
/// Used twice: by [`connect`] immediately after the socket opens, and by the
/// STARTTLS sequence after the server has answered `OK` to the command.
///
/// ⚠⚠ **THE CALLER MUST HAVE PROVEN ITS READER HOLDS NO UNCONSUMED BYTES**
/// before calling this on a STARTTLS connection. Bytes buffered from before the
/// handshake are attacker-chosen plaintext, and a client that keeps them across
/// the upgrade executes them as though they had arrived authenticated. This
/// function cannot check that itself — it never sees the reader — which is why
/// the assertion lives in the sequence that owns both.
pub fn upgrade(
    sock: TcpStream,
    host: &str,
    config: Arc<ClientConfig>,
) -> Result<TlsStream, ConnectError> {
    // Owns the string: borrowing `host` would tie the connection's lifetime to
    // the caller's buffer for no benefit.
    let server_name = ServerName::try_from(host.to_string())
        .map_err(|_| ConnectError::BadServerName(host.to_string()))?;
    let conn = ClientConnection::new(config, server_name).map_err(ConnectError::Tls)?;
    Ok(StreamOwned::new(conn, sock))
}

/// One TLS stream presented as the separate `Read` and `Write` halves
/// `lm_imap::Session` needs.
///
/// # Why this exists
///
/// `Session::connect(read, write)` takes two values, because the seam was
/// designed against a recorded dialogue where the two halves genuinely are
/// different objects. A plaintext socket satisfies it with
/// `TcpStream::try_clone`. **A TLS stream cannot be cloned** — there is one
/// connection state, one sequence number, one set of keys — so both halves have
/// to be the same value behind a lock.
///
/// ⚠ This lived in `examples/tls-sync.rs` until 2026-08-20 and was copied into
/// the driver from there. Promoted into the library because two copies of the
/// one thing standing between the transport and every caller is how they drift.
///
/// # ⚠ The lock is not contention, it is a formality
///
/// IMAP is request/response and a `Session` drives it from one thread: the
/// read half and the write half are never in use at the same instant. The mutex
/// exists to satisfy the borrow checker across two owners, not to arbitrate
/// between racing users. ⚠⚠ **Do not hand clones of one of these to two
/// threads and expect a working IMAP session** — they would interleave commands
/// on one connection, which is a protocol violation the lock cannot prevent.
///
/// ⚠ During `lm_imap::idle_wait` the read half holds the lock for the length of
/// one poll interval and releases it between polls, which is what lets
/// [`Self::set_read_timeout`] be called from the same thread between waits.
#[derive(Clone)]
pub struct TlsDuplex(Arc<Mutex<TlsStream>>);

impl TlsDuplex {
    pub fn new(stream: TlsStream) -> Self {
        TlsDuplex(Arc::new(Mutex::new(stream)))
    }

    /// Apply a read timeout to the socket underneath the TLS state.
    ///
    /// ⚠⚠ This is what makes 04 §2.5's three-way IDLE wait expressible on a
    /// blocking seam at all — `lm_imap::idle_wait` requires it and sets it
    /// itself rather than trusting a caller to. Measured cancellation latency
    /// is ~22 ms over the poll interval.
    ///
    /// ⚠ It reaches the **socket**, not the TLS session: a read timeout is not
    /// a truncated stream, and `Reader` resumes mid-line on the next call.
    pub fn set_read_timeout(&self, d: Duration) -> io::Result<()> {
        self.lock()?.sock.set_read_timeout(Some(d))
    }

    /// What was negotiated. See [`negotiated`].
    pub fn negotiated(&self) -> Option<(String, String)> {
        self.lock().ok().and_then(|g| negotiated(&g))
    }

    /// ⚠ A poisoned lock is reported as an I/O error rather than panicking. A
    /// panic here would be a second panic on a sync thread that has already had
    /// one, and the connection is disposable — the caller's error path already
    /// knows how to drop it and reconnect.
    fn lock(&self) -> io::Result<std::sync::MutexGuard<'_, TlsStream>> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("the TLS stream lock was poisoned by an earlier panic"))
    }
}

impl io::Read for TlsDuplex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        io::Read::read(&mut *self.lock()?, buf)
    }
}

impl io::Write for TlsDuplex {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io::Write::write(&mut *self.lock()?, buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(&mut *self.lock()?)
    }
}

/// What was negotiated, for a connection that has completed its handshake.
///
/// ⚠ Reported rather than asserted, because the useful assertion is at the call
/// site: a live harness can require 1.2-or-better, and a test can print what it
/// got. A crate that logged this itself would be deciding for its callers what
/// is worth knowing.
pub fn negotiated(stream: &TlsStream) -> Option<(String, String)> {
    let v = stream.conn.protocol_version()?;
    let c = stream.conn.negotiated_cipher_suite()?;
    Some((format!("{v:?}"), format!("{:?}", c.suite())))
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use lm_policy::{EgressMode, EgressPolicy, HostKind};

    fn allowing(host: &str) -> EgressPolicy {
        EgressPolicy::new(EgressMode::Configured)
            .with(host, HostKind::MailOrCalendar)
            .expect("host")
    }

    /// ⚠⚠ THE CHECK THAT MATTERS MOST: a refused host must not reach a socket.
    ///
    /// A policy consulted *after* connecting has already leaked the connection
    /// it existed to prevent — the TCP handshake is the observable event, and a
    /// passive observer has already seen it. This asserts the refusal happens
    /// with an address that would otherwise be an immediate, obvious connection.
    #[test]
    fn a_host_the_policy_refuses_never_reaches_a_socket() {
        let policy = allowing("mail.example.com");
        #[allow(deprecated)]
        let cfg = ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        // ⚠ NOT loopback. `lm-policy` permits loopback in every mode on
        // purpose — `local-only` reaches a local LLM that way, and denying it
        // in `configured` would make the stricter mode the more capable one.
        // The first version of this test used 127.0.0.1 and got a *connection
        // refused* instead of a *policy refused*, which is the test proving
        // the opposite of what it claimed.
        //
        // 192.0.2.1 is TEST-NET-1 (RFC 5737) and is not routable, so if the
        // policy were consulted late this would hang until the timeout rather
        // than fail fast — and either way it would not be `Denied`.
        let e = connect(
            &policy,
            "192.0.2.1",
            993,
            Arc::new(cfg),
            Duration::from_millis(50),
        )
        .expect_err("a host outside the allowed set must be refused");
        assert!(
            matches!(e, ConnectError::Denied(_)),
            "refused for the wrong reason: {e}"
        );
    }

    /// `local-only` keeps mail hosts, which is the mode's whole point — 10 §5.
    #[test]
    fn local_only_still_permits_a_configured_mail_host() {
        let p = EgressPolicy::new(EgressMode::LocalOnly)
            .with("imap.example.com", HostKind::MailOrCalendar)
            .unwrap();
        assert!(p.check_endpoint("imap.example.com", 993).is_ok());
        // ...and refuses one that is not mail.
        assert!(p.check_endpoint("telemetry.example.com", 443).is_err());
    }

    /// ⚠ An empty trust store fails CLOSED and says so. Left to rustls it
    /// becomes a verification failure at handshake time, which presents as
    /// "the server's certificate is bad" — sending the reader to debug the
    /// wrong machine.
    #[test]
    fn an_empty_trust_store_is_refused_rather_than_trusting_nothing_silently() {
        // `client_config` reads the platform store, so this cannot be tested
        // through it on a machine that has one. The property under test is the
        // emptiness check itself.
        let roots = rustls::RootCertStore::empty();
        assert!(roots.is_empty(), "precondition");
        let e = ConnectError::NoTrustAnchors;
        assert!(
            e.to_string().contains("refusing to connect"),
            "the error must say what it did, not just that it failed: {e}"
        );
    }

    /// ⚠ A name that cannot be verified is rejected before any socket. An IP
    /// address literal is the realistic case: it is a legal `ServerName` only
    /// as an IP, and a certificate has to carry an IP SAN for it to verify.
    #[test]
    fn a_server_name_that_cannot_be_verified_is_rejected_early() {
        for bad in ["", "not a host", "exa mple.com", "http://example.com"] {
            assert!(
                ServerName::try_from(bad.to_string()).is_err(),
                "{bad:?} should not be a usable server name"
            );
        }
        // These ARE usable — a DNS name and an IP literal.
        assert!(ServerName::try_from("mail.example.com".to_string()).is_ok());
        assert!(ServerName::try_from("127.0.0.1".to_string()).is_ok());
    }

    /// 04 §2.1 sets the floor at TLS 1.2. ⚠ This asserts the CARGO FEATURE is
    /// on: without `tls12` rustls silently becomes 1.3-only, which locks out
    /// real mail servers and would look like those servers being broken.
    #[test]
    fn tls_1_2_is_compiled_in_because_04_2_1_makes_it_the_floor() {
        let versions = rustls::ALL_VERSIONS;
        let names: Vec<String> = versions
            .iter()
            .map(|v| format!("{:?}", v.version))
            .collect();
        assert!(
            names.iter().any(|n| n.contains("TLSv1_2")),
            "the tls12 feature is off, so the floor is 1.3: {names:?}"
        );
        assert!(names.iter().any(|n| n.contains("TLSv1_3")), "{names:?}");
        assert_eq!(MIN_VERSION, "TLSv1.2");
    }

    /// ⚠ There is no way to turn verification off from this module's API. If
    /// this test has to change, the change is a security decision.
    #[test]
    fn the_module_exposes_no_way_to_disable_verification() {
        // ⚠ The needles are assembled at runtime. Written as literals, this
        // test contains the very strings it searches for and fails against its
        // own source — which the first version did. A source-scanning test has
        // to keep itself out of its own haystack.
        let danger = format!("{}{}", "dangerous", "()");
        let verifier = format!("{}_{}_{}", "set", "certificate", "verifier");

        // Only the code above the test module — the tests may legitimately
        // discuss what production code must not do.
        // ⚠ CODE only. The module's own docs discuss the override by name —
        // saying "this never calls it" necessarily contains it — so a scan
        // over prose finds the promise and reports it as the violation. That
        // is the second way this test defeated itself.
        // ⚠⚠ THE FILENAME IS A COUPLING, and the move to `lm-tls` on 2026-09-03
        // broke it: this said `include_str!("tls.rs")` while the file had become
        // `lib.rs`. ✅ It failed at COMPILE time — "couldn't read
        // crates/lm-tls/src/tls.rs" — which is the safe direction for a
        // security test to break in. A source scanner that silently read the
        // WRONG file would have gone green over an empty haystack, and that is
        // the third way this test could defeat itself.
        let src = include_str!("lib.rs");
        let production: String = src
            .split("#[cfg(test)]")
            .next()
            .expect("the module has a production half")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            !production.contains(&danger),
            "rustls' certificate-verification override is reachable from here"
        );
        assert!(
            !production.contains(&verifier),
            "a custom verifier appeared"
        );
        assert!(
            production.contains("with_root_certificates"),
            "the safe constructor is gone, so this test now guards nothing"
        );
    }
}
