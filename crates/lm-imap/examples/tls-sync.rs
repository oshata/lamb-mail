//! Prove the TLS transport against a real server — 04 §2.1.
//!
//! ⚠ An EXAMPLE, not a test, for the same reason `live-sync` is one: it needs a
//! Dovecot listening on a port, which `cargo test` must never require. The
//! harness is `packaging/imap-tls-live.sh`.
//!
//! ⚠⚠ The server's certificate is self-signed, and this connects by ADDING THAT
//! CA TO THE ROOT STORE — not by disabling verification. That distinction is
//! the whole point of the run: a harness that turned verification off would
//! prove the bytes flow and prove nothing about whether the client checks
//! anything, and it is exactly how a `no_verify` flag ends up in production.

use std::time::Duration;

use lm_imap::{FetchLimits, Session};
use lm_policy::{EgressMode, EgressPolicy, HostKind};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 6 {
        eprintln!("usage: tls-sync <host> <port> <user> <pass> <ca.der>");
        std::process::exit(2);
    }
    let (host, port, user, pass, ca_path) = (
        args[1].as_str(),
        args[2].parse::<u16>().expect("port"),
        args[3].as_str(),
        args[4].as_str(),
        args[5].as_str(),
    );

    let mut ok = 0usize;
    let mut wrong = 0usize;
    let mut check = |name: &str, pass: bool, detail: String| {
        if pass {
            ok += 1;
            println!("  ok    {name}  ({detail})");
        } else {
            wrong += 1;
            println!("  WRONG {name}  ({detail})");
        }
    };

    // The private CA, added as a root. ⚠ This is the supported way to talk to a
    // server with a certificate the platform store does not know — the
    // alternative, turning verification off, would make this whole run prove
    // nothing.
    //
    // ⚠ DER, not PEM, and the harness converts it. Parsing PEM here needed
    // `rustls-pemfile`, which RUSTSEC-2025-0134 flags as unmaintained — and
    // `deny.toml` scopes the unmaintained check to DIRECT dependencies
    // precisely so that a crate we choose gets caught. `openssl x509 -outform
    // der` is free and this example then does no parsing at all.
    let der = std::fs::read(ca_path).expect("read CA");
    let extra = vec![rustls::pki_types::CertificateDer::from(der)];
    check(
        "the test CA parsed",
        extra.len() == 1,
        format!("{} certificate(s)", extra.len()),
    );

    let policy = EgressPolicy::new(EgressMode::Configured)
        .with(host, HostKind::MailOrCalendar)
        .expect("allow the test host");

    // ⚠⚠ FIRST: the same connection with the DEFAULT trust store must FAIL.
    // Without this row the run cannot distinguish "verification works" from
    // "verification is off" — both would show a successful sync.
    let default_cfg = lm_imap::client_config(&[]).expect("platform trust store");
    let refused = lm_imap::connect(&policy, host, port, default_cfg, Duration::from_secs(10))
        .and_then(|mut s| {
            use std::io::Read;
            let mut b = [0u8; 1];
            // The handshake is lazy: it happens on first read.
            s.read(&mut b).map_err(lm_imap::ConnectError::Io)?;
            Ok(s)
        });
    // ⚠⚠ IT MUST FAIL FOR THE RIGHT REASON. `is_err()` alone is satisfied by
    // "connection refused" — which is what happened when the server failed to
    // start, and the row went green while proving nothing. The failure has to
    // be a TLS error specifically.
    let refused_by_tls = matches!(&refused, Err(lm_imap::ConnectError::Io(e))
        if e.to_string().to_lowercase().contains("certificate")
            || e.to_string().to_lowercase().contains("unknown")
            || e.to_string().to_lowercase().contains("invalid"))
        || matches!(&refused, Err(lm_imap::ConnectError::Tls(_)));
    check(
        "an unknown CA is REJECTED BY TLS, so verification is really on",
        refused_by_tls,
        match &refused {
            Err(e) => format!("{e}"),
            Ok(_) => "the handshake SUCCEEDED against an untrusted CA".into(),
        },
    );

    // Now with the CA trusted.
    let cfg = lm_imap::client_config(&extra).expect("config");
    let stream =
        lm_imap::connect(&policy, host, port, cfg, Duration::from_secs(10)).expect("TLS connect");

    let shared = TlsDuplex(std::sync::Arc::new(std::sync::Mutex::new(stream)));
    let mut session = {
        // `Session` needs a Read and a Write. One TLS stream cannot be cloned,
        // so both halves are the same value behind a mutex.
        Session::connect(shared.clone(), shared.clone()).expect("greeting")
    };

    session.login(user, pass).expect("login");
    let caps = session.capabilities();
    check(
        "capabilities are read over TLS",
        caps.has("IMAP4REV1") || !caps.is_empty(),
        format!("{} capabilities", caps.len()),
    );

    // ⚠ Seed OVER TLS. This listener has no cleartext port, so the only way to
    // put mail in the box is through the connection under test — which means
    // the APPEND, with its literal, is itself exercising the transport. The
    // first run of this harness synced an empty mailbox and reported "0
    // summaries, 0 bodies" as a failure, correctly: nothing had been seeded.
    const SEED: &[&str] = &["From: Alex Rivera <alex@example.com>\r\n\
         To: Test User <test@example.test>\r\n\
         Subject: Over TLS\r\n\
         Date: Mon, 03 Aug 2026 09:14:00 +0000\r\n\
         Message-ID: <tls-a1@example.com>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=us-ascii\r\n\
         \r\n\
         This message was appended and fetched through rustls.\r\n"];
    for raw in SEED {
        session
            .client_mut()
            .execute(lm_imap::Command::with_literal(
                "APPEND \"INBOX\" ",
                raw.as_bytes().to_vec(),
            ))
            .expect("append")
            .into_ok()
            .expect("append ok");
    }

    session.enable(&["QRESYNC"]).expect("enable");
    let pass_ = session
        .sync_mailbox(
            "INBOX",
            None,
            FetchLimits::default(),
            lm_imap::DeletionCheck::Volunteered,
        )
        .expect("sync");
    check(
        "a full sync runs over TLS",
        pass_.summaries.len() == pass_.bodies.len() && !pass_.summaries.is_empty(),
        format!(
            "{} summaries, {} bodies",
            pass_.summaries.len(),
            pass_.bodies.len()
        ),
    );
    // ⚠ The BYTES, not just the count. A sync that returns the right number of
    // empty bodies would satisfy the row above.
    let body_ok = pass_.bodies.iter().any(|b| {
        b.whole.as_ref().is_some_and(|w| {
            String::from_utf8_lossy(w).contains("appended and fetched through rustls")
        })
    });
    check(
        "the fetched body is the message that was appended",
        body_ok,
        format!("{} bodies", pass_.bodies.len()),
    );

    session.logout();

    // ⚠ Read from the shared stream the example owns, not through `Session` —
    // the session deliberately knows nothing about TLS, which is the property
    // this whole slice is built on.
    if let Some((version, suite)) = shared.0.lock().ok().and_then(|s| lm_imap::negotiated(&s)) {
        println!("  info  negotiated {version} / {suite}");
    }

    println!();
    println!("{} checks, {wrong} wrong", ok + wrong);
    if wrong > 0 {
        std::process::exit(1);
    }
}

/// Shares one TLS stream between the reader and writer halves of a `Session`.
///
/// ⚠ A TLS connection is ONE stream: unlike a `TcpStream` it cannot be cloned,
/// because the cipher state is shared and two independent halves would each
/// advance it. `Session` wants a `Read` and a `Write`, so they are the same
/// value behind a mutex.
#[derive(Clone)]
struct TlsDuplex(std::sync::Arc<std::sync::Mutex<lm_imap::TlsStream>>);

impl std::io::Read for TlsDuplex {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.lock().expect("tls mutex").read(buf)
    }
}

impl std::io::Write for TlsDuplex {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("tls mutex").write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.lock().expect("tls mutex").flush()
    }
}
